use super::{
    DEFAULT_LAYOUT, DesktopConfig, VisibilityChange, WindowDraw, Workspace, borders,
    parse_edit_value, undo_limit_from, window_title_rect,
};
use crate::settings::Overrides;
use ouroboroswm_core::{ObjectId, Rect};
use ouroboroswm_inspect::AttributeKind;
use ouroboroswm_ui::{
    ActionTarget, BehaviorOutcome, EffectIntent, EventKind, GestureInput, GestureKind,
    GesturePhase, KeyMods, Presentation,
};
use serde_json::json;

#[test]
fn list_and_map_text_parsing_requires_json_shapes() {
    assert_eq!(
        parse_edit_value("[1, \"two\", true]", &AttributeKind::List),
        Ok(json!([1, "two", true]))
    );
    assert_eq!(
        parse_edit_value("{\"width\": 10, \"visible\": false}", &AttributeKind::Map),
        Ok(json!({"width": 10, "visible": false}))
    );
    assert!(parse_edit_value("{\"a\": 1}", &AttributeKind::List).is_err());
    assert!(parse_edit_value("[1, 2]", &AttributeKind::Map).is_err());
    assert!(parse_edit_value("[1,", &AttributeKind::List).is_err());
    assert!(parse_edit_value("{not json}", &AttributeKind::Map).is_err());
}

#[test]
fn color_text_parsing_accepts_hex_with_or_without_hash() {
    assert_eq!(
        parse_edit_value("#0AFF0A", &AttributeKind::Color),
        Ok(json!("#0aff0a"))
    );
    assert_eq!(
        parse_edit_value("89b4fa", &AttributeKind::Color),
        Ok(json!("#89b4fa"))
    );
    assert_eq!(
        parse_edit_value("#00000000", &AttributeKind::Color),
        Ok(json!("#00000000"))
    );
    assert!(parse_edit_value("#12345", &AttributeKind::Color).is_err());
    assert!(parse_edit_value("#zzzzzz", &AttributeKind::Color).is_err());
}

#[test]
fn default_config_provides_desktop_values() {
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config
        .load(include_str!("../../../../assets/default.lua"))
        .unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    assert_eq!(desktop.name, "OuroborosWM");
    assert_eq!(desktop.width, 1920.0);
    assert_eq!(desktop.height, 1080.0);
    assert_eq!(desktop.panel_height, 36.0);
}

#[test]
fn config_scale_defaults_to_one_and_rejects_invalid_values() {
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config
        .load(include_str!("../../../../assets/default.lua"))
        .unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    assert_eq!(desktop.scale, 1.0);

    let source = format!(
        "{}\nconfig.desktop.scale = 1.5",
        include_str!("../../../../assets/default.lua")
    );
    let mut scaled = ouroboroswm_config::ReloadableConfig::new().unwrap();
    scaled.load(&source).unwrap();
    assert_eq!(
        DesktopConfig::from_runtime(scaled.current()).unwrap().scale,
        1.5
    );

    for invalid in ["0", "-1"] {
        let source = format!(
            "{}\nconfig.desktop.scale = {invalid}",
            include_str!("../../../../assets/default.lua")
        );
        let mut broken = ouroboroswm_config::ReloadableConfig::new().unwrap();
        broken.load(&source).unwrap();
        assert!(
            DesktopConfig::from_runtime(broken.current()).is_err(),
            "scale {invalid} must be rejected"
        );
    }
}

#[test]
fn per_output_scales_are_parsed_and_validated() {
    let source = format!(
        "{}\nconfig.outputs = {{ [\"eDP-1\"] = {{ scale = 1.5 }}, [\"DP-1\"] = {{ scale = 2 }} }}",
        include_str!("../../../../assets/default.lua")
    );
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config.load(&source).unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    assert_eq!(desktop.scale, 1.0);
    assert_eq!(desktop.output_scales.get("eDP-1"), Some(&1.5));
    assert_eq!(desktop.output_scales.get("DP-1"), Some(&2.0));

    let invalid = format!(
        "{}\nconfig.outputs = {{ [\"eDP-1\"] = {{ scale = 0 }} }}",
        include_str!("../../../../assets/default.lua")
    );
    let mut broken = ouroboroswm_config::ReloadableConfig::new().unwrap();
    broken.load(&invalid).unwrap();
    assert!(DesktopConfig::from_runtime(broken.current()).is_err());
}

#[test]
fn theme_rule_computes_panel_style() {
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config
        .load(include_str!("../../../../assets/default.lua"))
        .unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    let styles = desktop.theme().unwrap();
    let style = styles
        .compute(&ouroboroswm_style::StyleTarget::new(1, "panel"), None)
        .unwrap();
    assert_eq!(
        style.get("background").and_then(|value| value.as_str()),
        Some("#1e1e2e")
    );
    assert_eq!(
        style.get("thickness").and_then(|value| value.as_f64()),
        Some(36.0)
    );
}

fn desktop() -> DesktopConfig {
    DesktopConfig {
        name: "test".into(),
        width: 1920.0,
        height: 1080.0,
        panel_height: 32.0,
        background: "#111111".into(),
        panel_background: "#222222".into(),
        panel_foreground: "#ffffff".into(),
        focus_border: "#89b4fa".into(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    }
}

#[test]
fn inline_style_edit_updates_the_panel_computed_style() {
    let workspace = super::Workspace::new(&desktop()).unwrap();
    let original = workspace.panel_style.get("background").cloned();
    let mut workspace = workspace;
    workspace
        .set_style_attribute(workspace.panel, "background", serde_json::json!("#abcdef"))
        .unwrap();
    assert_ne!(workspace.panel_style.get("background").cloned(), original);
    assert_eq!(
        workspace
            .panel_style
            .get("background")
            .and_then(serde_json::Value::as_str),
        Some("#abcdef")
    );
}

#[test]
fn lua_click_mutates_the_object_style() {
    let source = r##"
            function ui()
                local panel = wm.spawn("panel", nil, {
                    name = "panel",
                    rect = { x = 0, y = 0, width = 200, height = 32 },
                    attributes = { thickness = 32 },
                })
                wm.spawn("button", panel, {
                    name = "menu",
                    rect = { x = 4, y = 4, width = 40, height = 24 },
                    attributes = { label = "Menu" },
                    on_click = function(self, event)
                        return { consume = true, effects = { wm.effect.set(self.id, "background", "#ff0000") } }
                    end,
                })
            end

            function layout(ctx) return {} end
        "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let menu = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("menu"))
        .unwrap();
    let rect = workspace.tree.object(menu).unwrap().rect();
    assert!(workspace.wants_pointer(menu));
    let consumed = workspace
        .dispatch_pointer(
            ouroboroswm_ui::EventKind::Click,
            f64::from(rect.x + rect.width / 2.0),
            f64::from(rect.y + rect.height / 2.0),
            Some(1),
        )
        .unwrap();
    assert!(consumed.consumed);
    assert_eq!(
        workspace
            .styles
            .effective(menu)
            .unwrap()
            .get("background")
            .and_then(serde_json::Value::as_str),
        Some("#ff0000")
    );
}

#[test]
fn client_window_is_the_pointer_target_and_has_no_lua_handler() {
    let mut demo = super::Demo::build(&desktop()).unwrap();
    assert_eq!(demo.workspace.object_at(500.0, 400.0), Some(demo.window));
    assert!(!demo.workspace.wants_pointer(demo.window));
    let consumed = demo
        .workspace
        .dispatch_pointer(
            ouroboroswm_ui::EventKind::PointerDown,
            500.0,
            400.0,
            Some(0x110),
        )
        .unwrap();
    assert!(!consumed.consumed);
}

fn opened_window(workspace: &mut super::Workspace) -> ObjectId {
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(0.0, 0.0, 100.0, 100.0),
        )
        .unwrap();
    workspace.refresh_styles().unwrap();
    workspace.dispatch_window_open(window).unwrap();
    window
}

fn settle_animations(workspace: &mut super::Workspace) {
    use std::time::{Duration, Instant};

    let start = Instant::now();
    for step in 0..60 {
        workspace.tick_frame(start + Duration::from_millis(step * 20));
    }
}

fn click_at(workspace: &mut super::Workspace, x: f64, y: f64) {
    for kind in [
        EventKind::PointerDown,
        EventKind::PointerUp,
        EventKind::Click,
    ] {
        assert!(
            workspace
                .dispatch_pointer(kind, x, y, Some(0x110))
                .unwrap()
                .consumed,
            "click phase {kind:?} was not consumed"
        );
    }
}

/// Center of one titlebar control. Controls are 20 px wide with a 4 px gap and
/// an 8 px right margin, so their centers are 10/34/58 px from the right edge.
fn titlebar_control_center(
    workspace: &super::Workspace,
    window: ObjectId,
    distance_from_right: f32,
) -> (f64, f64) {
    let rect = workspace.tree.object(window).unwrap().rect();
    (
        f64::from(rect.x + rect.width - distance_from_right),
        f64::from(rect.y + 15.0),
    )
}

#[test]
fn windows_of_the_same_app_get_distinct_names() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let first = opened_window(&mut workspace);
    let second = opened_window(&mut workspace);

    workspace.assign_window_name(first, "kitty").unwrap();
    workspace.assign_window_name(second, "kitty").unwrap();
    assert_eq!(workspace.object_path_key(first).unwrap(), "window:kitty");
    assert_eq!(workspace.object_path_key(second).unwrap(), "window:kitty#2");

    workspace.assign_window_name(first, "foot").unwrap();
    assert_eq!(workspace.object_path_key(first).unwrap(), "window:foot");
    assert_eq!(workspace.object_path_key(second).unwrap(), "window:kitty#2");

    workspace.name_object(second, "custom".to_owned()).unwrap();
    workspace.assign_window_name(second, "foot").unwrap();
    assert_eq!(workspace.object_path_key(second).unwrap(), "custom");
}

#[test]
fn lua_title_drag_moves_and_clamps_the_window() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(100.0, 100.0, 800.0, 600.0)
    );

    let down = workspace
        .dispatch_pointer(EventKind::PointerDown, 200.0, 110.0, Some(0x110))
        .unwrap();
    assert!(down.consumed);
    assert!(down.capture);

    let moved = workspace
        .dispatch_pointer_to(EventKind::PointerMove, window, 250.0, 160.0, None)
        .unwrap();
    assert!(moved.consumed);
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(150.0, 150.0, 800.0, 600.0)
    );

    workspace
        .dispatch_pointer_to(EventKind::PointerMove, window, -10_000.0, -10_000.0, None)
        .unwrap();
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(0.0, 0.0, 800.0, 600.0)
    );

    let up = workspace
        .dispatch_pointer_to(EventKind::PointerUp, window, 0.0, 0.0, Some(0x110))
        .unwrap();
    assert!(up.consumed);
}

#[test]
fn lua_right_edge_resize_respects_the_minimum_size() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);

    let down = workspace
        .dispatch_pointer(EventKind::PointerDown, 897.0, 400.0, Some(0x110))
        .unwrap();
    assert!(down.capture);

    workspace
        .dispatch_pointer_to(EventKind::PointerMove, window, 957.0, 400.0, None)
        .unwrap();
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(100.0, 100.0, 860.0, 600.0)
    );

    workspace
        .dispatch_pointer_to(EventKind::PointerMove, window, -10_000.0, 400.0, None)
        .unwrap();
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(100.0, 100.0, 64.0, 600.0)
    );
}

#[test]
fn lua_body_press_focuses_without_capturing_the_pointer() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);

    let down = workspace
        .dispatch_pointer(EventKind::PointerDown, 400.0, 400.0, Some(0x110))
        .unwrap();
    assert!(!down.consumed);
    assert!(!down.capture);
    assert_eq!(workspace.tree.focused(), Some(window));
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(100.0, 100.0, 800.0, 600.0)
    );
}

#[test]
fn lua_shift_tab_cycles_the_stack_backwards() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let first = opened_window(&mut workspace);
    let _second = opened_window(&mut workspace);
    let third = opened_window(&mut workspace);
    assert_eq!(workspace.tree.focused(), Some(third));

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 15, 0.0, 0.0, true, true)
            .unwrap()
    );
    assert_eq!(workspace.tree.focused(), Some(first));
}

#[test]
fn default_panel_widgets_do_not_overlap() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let names = [
        "menu",
        "workspaces",
        "panel-title",
        "taskbar",
        "clock",
        "session",
    ];
    for (width, height) in [
        (1920.0, 1080.0),
        (1366.0, 768.0),
        (1280.0, 720.0),
        (800.0, 600.0),
        (400.0, 300.0),
    ] {
        workspace.resize(width, height).unwrap();
        let mut rects = Vec::new();
        for name in names {
            let id = workspace
                .tree
                .preorder()
                .into_iter()
                .find(|id| workspace.object_name(*id) == Some(name))
                .unwrap();
            let rect = workspace.tree.object(id).unwrap().rect();
            assert!(
                rect.x >= 0.0 && rect.x + rect.width <= width,
                "{name} escapes the {width}px panel: {rect:?}"
            );
            if rect.width > 0.0 {
                rects.push((name, rect));
            }
        }
        for (index, (name, rect)) in rects.iter().enumerate() {
            for (other_name, other) in &rects[index + 1..] {
                assert!(
                    rect.intersection(*other).is_none(),
                    "{name} overlaps {other_name} at {width}px: {rect:?} vs {other:?}"
                );
            }
        }
    }
}

#[test]
fn super_toggles_the_launcher_without_a_focused_window() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let launcher = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("launcher"))
        .expect("default launcher");
    assert!(!workspace.tree.object(launcher).unwrap().visible());
    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 125, 0.0, 0.0, false, false)
            .unwrap()
    );
    assert!(!workspace.tree.object(launcher).unwrap().visible());
    assert!(
        workspace
            .dispatch_key(EventKind::KeyUp, 125, 0.0, 0.0, false, false)
            .unwrap()
    );
    assert!(workspace.tree.object(launcher).unwrap().visible());
    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 125, 0.0, 0.0, false, false)
            .unwrap()
    );
    assert!(
        workspace
            .dispatch_key(EventKind::KeyUp, 125, 0.0, 0.0, false, false)
            .unwrap()
    );
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(launcher).unwrap().visible());
}

#[test]
fn super_combo_does_not_open_the_launcher() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let launcher = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("launcher"))
        .expect("default launcher");
    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 125, 0.0, 0.0, false, false)
            .unwrap()
    );
    assert!(
        !workspace
            .dispatch_key_with_mods(
                EventKind::KeyDown,
                20,
                0.0,
                0.0,
                KeyMods {
                    super_key: true,
                    text: Some('t'),
                    ..KeyMods::default()
                },
            )
            .unwrap()
    );
    workspace
        .dispatch_key(EventKind::KeyUp, 20, 0.0, 0.0, false, false)
        .unwrap();
    workspace
        .dispatch_key(EventKind::KeyUp, 125, 0.0, 0.0, false, false)
        .unwrap();
    assert!(!workspace.tree.object(launcher).unwrap().visible());
}

#[test]
fn menu_button_toggles_the_launcher_object() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let menu = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("menu"))
        .unwrap();
    let launcher = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("launcher"))
        .unwrap();
    assert!(!workspace.tree.object(launcher).unwrap().visible());
    let rect = workspace.tree.object(menu).unwrap().rect();
    let point = (
        f64::from(rect.x + rect.width / 2.0),
        f64::from(rect.y + rect.height / 2.0),
    );

    let opened = workspace
        .dispatch_pointer(EventKind::Click, point.0, point.1, Some(1))
        .unwrap();
    assert!(opened.consumed);
    assert!(workspace.tree.object(launcher).unwrap().visible());

    workspace
        .dispatch_pointer(EventKind::Click, point.0, point.1, Some(1))
        .unwrap();
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(launcher).unwrap().visible());
}

#[test]
fn workspace_bar_click_switches_workspaces() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let bar = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("workspaces"))
        .unwrap();
    let rect = workspace.tree.object(bar).unwrap().rect();
    let slot = rect.width / 9.0;
    let center_y = f64::from(rect.y + rect.height / 2.0);

    let switched = workspace
        .dispatch_pointer(
            ouroboroswm_ui::EventKind::Click,
            f64::from(rect.x + slot * 1.5),
            center_y,
            Some(0x110),
        )
        .unwrap();
    assert!(switched.consumed);
    assert!(!workspace.tree.object(window).unwrap().visible());

    let restored = workspace
        .dispatch_pointer(
            ouroboroswm_ui::EventKind::Click,
            f64::from(rect.x + slot * 0.5),
            center_y,
            Some(0x110),
        )
        .unwrap();
    assert!(restored.consumed);
    assert!(workspace.tree.object(window).unwrap().visible());
    assert_eq!(workspace.tree.focused(), Some(window));
}

#[test]
fn lua_maximize_uses_attributes_and_tracks_output_resize() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let original = workspace.tree.object(window).unwrap().rect();

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 68, 0.0, 0.0, true, false)
            .unwrap()
    );
    let inspector = workspace.shell.inspector();
    assert_eq!(
        inspector.get_computed(window, "maximized").unwrap(),
        serde_json::json!(true)
    );
    assert!(
        inspector
            .get_computed(window, "restore_rect")
            .unwrap()
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );

    workspace.resize(1280.0, 720.0).unwrap();
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(0.0, 44.0, 1280.0, 668.0)
    );

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 68, 0.0, 0.0, true, false)
            .unwrap()
    );
    assert_eq!(workspace.tree.object(window).unwrap().rect(), original);
}

#[test]
fn lua_workspaces_hide_and_restore_windows() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let first = opened_window(&mut workspace);
    let second = opened_window(&mut workspace);

    assert!(workspace.tree.object(first).unwrap().visible());
    assert!(workspace.tree.object(second).unwrap().visible());

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 3, 0.0, 0.0, true, false)
            .unwrap()
    );
    assert!(!workspace.tree.object(first).unwrap().visible());
    assert!(!workspace.tree.object(second).unwrap().visible());
    assert_eq!(workspace.tree.focused(), Some(workspace.root));

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 2, 0.0, 0.0, true, false)
            .unwrap()
    );
    assert!(workspace.tree.object(first).unwrap().visible());
    assert!(workspace.tree.object(second).unwrap().visible());
    assert_eq!(workspace.tree.focused(), Some(second));
}

#[test]
fn lua_maximize_toggles_the_window_rect() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let original = workspace.tree.object(window).unwrap().rect();

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 68, 0.0, 0.0, true, false)
            .unwrap()
    );
    let maximized = workspace.tree.object(window).unwrap().rect();
    assert_eq!(maximized.x, 0.0);
    assert_eq!(maximized.y, 36.0 + 8.0);
    assert_eq!(maximized.width, 1920.0);
    assert_eq!(maximized.height, 1080.0 - 44.0 - 8.0);
    assert_eq!(workspace.take_resized_windows(), vec![window]);

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 68, 0.0, 0.0, true, false)
            .unwrap()
    );
    assert_eq!(workspace.tree.object(window).unwrap().rect(), original);
}

#[test]
fn lua_fullscreen_covers_the_output_and_stacks_above_the_panel() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let original = workspace.tree.object(window).unwrap().rect();

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 87, 0.0, 0.0, true, false)
            .unwrap()
    );
    let fullscreen = workspace.tree.object(window).unwrap().rect();
    assert_eq!(fullscreen, Rect::new(0.0, 0.0, 1920.0, 1080.0));
    assert!(workspace.window_fullscreen(window));
    let z = workspace.tree.object(window).unwrap().z();
    assert!(
        z > 1000,
        "z={z} fullscreen={}",
        workspace.window_fullscreen(window)
    );
    assert_eq!(workspace.take_resized_windows(), vec![window]);

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 87, 0.0, 0.0, true, false)
            .unwrap()
    );
    assert_eq!(workspace.tree.object(window).unwrap().rect(), original);
    assert!(!workspace.window_fullscreen(window));
}

#[test]
fn client_move_and_resize_requests_drive_the_lua_drag_policy() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let original = workspace.tree.object(window).unwrap().rect();

    let move_outcome = workspace
        .dispatch_window_move_request(window, original.x as f64, original.y as f64)
        .unwrap();
    assert!(move_outcome.consumed && move_outcome.capture);
    let moved = workspace
        .dispatch_pointer_to(
            EventKind::PointerMove,
            window,
            f64::from(original.x) + 40.0,
            f64::from(original.y) + 30.0,
            None,
        )
        .unwrap();
    assert!(moved.consumed);
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(
            original.x + 40.0,
            original.y + 30.0,
            original.width,
            original.height
        )
    );

    let resize_outcome = workspace
        .dispatch_window_resize_request(window, 0.0, 0.0, "bottom_right")
        .unwrap();
    assert!(resize_outcome.consumed && resize_outcome.capture);
    let resized = workspace
        .dispatch_pointer_to(EventKind::PointerMove, window, 80.0, 60.0, None)
        .unwrap();
    assert!(resized.consumed);
    let rect = workspace.tree.object(window).unwrap().rect();
    assert_eq!(rect.width, original.width + 80.0);
    assert_eq!(rect.height, original.height + 60.0);
}

#[test]
fn super_opens_the_launcher_and_typing_filters_it() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let launcher = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "launcher").then_some(*id))
        .unwrap();
    let scrim = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "launcher-scrim").then_some(*id))
        .unwrap();
    assert!(!workspace.tree.object(launcher).unwrap().visible());

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 125, 0.0, 0.0, false, false)
            .unwrap()
    );
    assert!(
        workspace
            .dispatch_key(EventKind::KeyUp, 125, 0.0, 0.0, false, false)
            .unwrap()
    );
    assert!(workspace.tree.object(launcher).unwrap().visible());
    assert!(workspace.tree.object(scrim).unwrap().visible());

    // "fire" => only the Browser card remains. The text comes from xkb, not a
    // US evdev table, so the actual key codes are irrelevant here.
    for (key, character) in [(33, 'f'), (23, 'i'), (19, 'r'), (18, 'e')] {
        assert!(
            workspace
                .dispatch_key_with_mods(
                    EventKind::KeyDown,
                    key,
                    0.0,
                    0.0,
                    KeyMods {
                        text: Some(character),
                        ..KeyMods::default()
                    },
                )
                .unwrap()
        );
    }
    let scene = workspace
        .scene(
            &desktop(),
            &[],
            ouroboroswm_renderer::MaterialId::from_raw(0),
        )
        .unwrap();
    assert!(scene.commands().iter().any(|command| matches!(
        command,
        ouroboroswm_renderer::DrawCommand::Text { text, .. } if text.contains("Search: fire")
    )));

    // Backspace empties the query, Escape then closes the modal.
    for _ in 0..4 {
        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 14, 0.0, 0.0, false, false)
                .unwrap()
        );
    }
    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 1, 0.0, 0.0, false, false)
            .unwrap()
    );
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(launcher).unwrap().visible());
    assert!(!workspace.tree.object(scrim).unwrap().visible());
}

#[test]
fn lua_focus_handler_runs_when_tree_focus_changes() {
    let source = format!(
        r#"{DEFAULT_LAYOUT}
        function ui()
            wm.behavior("window", {{
                on_focus = function(self, event)
                    if self.focused then
                        return {{ effects = {{ wm.effect.set(self.id, "title", "Focused") }} }}
                    end
                end,
            }})
            wm.spawn("window", nil, {{
                name = "w",
                rect = {{ x = 10, y = 20, width = 300, height = 200 }},
            }})
        end"#
    );
    let mut workspace = super::Workspace::with_layout(&desktop(), &source).unwrap();
    let window = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "w").then_some(*id))
        .unwrap();

    workspace.focus_window(window).unwrap();

    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "title")
            .unwrap(),
        json!("Focused")
    );
}

#[test]
fn lua_close_request_handler_can_veto_a_close() {
    let source = format!(
        r#"{DEFAULT_LAYOUT}
        function ui()
            wm.behavior("window", {{
                on_window_close_request = function(self, event)
                    return {{ consume = true, effects = {{ wm.effect.set(self.id, "title", "Kept") }} }}
                end,
            }})
            wm.spawn("window", nil, {{
                name = "w",
                rect = {{ x = 10, y = 20, width = 300, height = 200 }},
            }})
        end"#
    );
    let mut workspace = super::Workspace::with_layout(&desktop(), &source).unwrap();
    let window = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "w").then_some(*id))
        .unwrap();

    workspace.request_close(window).unwrap();

    assert!(workspace.take_close_requests().is_empty());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "title")
            .unwrap(),
        json!("Kept")
    );
}

#[test]
fn an_invalid_effect_rejects_the_whole_handler_batch() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let before = workspace
        .shell
        .inspector()
        .get_computed(window, "title")
        .unwrap();

    let outcome = BehaviorOutcome {
        consumed: true,
        effects: vec![
            EffectIntent::SetAttribute {
                target: ActionTarget::Object(window),
                property: "title".to_owned(),
                value: json!("Changed"),
            },
            EffectIntent::SetAttribute {
                target: ActionTarget::Object(window),
                property: "no_such_property".to_owned(),
                value: json!(1),
            },
        ],
        ..BehaviorOutcome::default()
    };
    let result = workspace.apply_outcome(window, outcome).unwrap();

    assert!(result.consumed);
    assert!(!result.capture);
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "title")
            .unwrap(),
        before
    );
}

#[test]
fn lua_titlebar_close_button_queues_a_close_request() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let (x, y) = titlebar_control_center(&workspace, window, 10.0);
    click_at(&mut workspace, x, y);
    settle_animations(&mut workspace);
    assert_eq!(workspace.take_close_requests(), vec![window]);
}

#[test]
fn lua_titlebar_minimize_button_hides_the_window() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let (x, y) = titlebar_control_center(&workspace, window, 58.0);
    click_at(&mut workspace, x, y);
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(window).unwrap().visible());
    assert_eq!(workspace.tree.focused(), Some(workspace.root));
}

#[test]
fn lua_titlebar_maximize_button_toggles_the_window_rect() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let original = workspace.tree.object(window).unwrap().rect();

    let (x, y) = titlebar_control_center(&workspace, window, 34.0);
    click_at(&mut workspace, x, y);
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(0.0, 44.0, 1920.0, 1028.0)
    );
    assert_eq!(workspace.take_resized_windows(), vec![window]);

    let (x, y) = titlebar_control_center(&workspace, window, 34.0);
    click_at(&mut workspace, x, y);
    assert_eq!(workspace.tree.object(window).unwrap().rect(), original);
}

#[test]
fn session_button_opens_the_menu_and_logout_queues_an_action() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let button = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "session").then_some(*id))
        .unwrap();
    let menu = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "session-menu").then_some(*id))
        .unwrap();
    assert!(!workspace.tree.object(menu).unwrap().visible());

    let rect = workspace.tree.object(button).unwrap().rect();
    assert!(
        workspace
            .dispatch_pointer(
                EventKind::Click,
                f64::from(rect.x + rect.width / 2.0),
                f64::from(rect.y + rect.height / 2.0),
                Some(1),
            )
            .unwrap()
            .consumed
    );
    assert!(workspace.tree.object(menu).unwrap().visible());

    // Logout row: menu header + half a row.
    let menu_rect = workspace.tree.object(menu).unwrap().rect();
    click_at(
        &mut workspace,
        f64::from(menu_rect.x + menu_rect.width / 2.0),
        f64::from(menu_rect.y + 30.0 + 15.0),
    );
    assert_eq!(
        workspace.take_session_actions(),
        vec![ouroboroswm_ui::SessionAction::Logout]
    );
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(menu).unwrap().visible());
}

#[test]
fn escape_closes_the_session_menu() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let button = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "session").then_some(*id))
        .unwrap();
    let menu = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "session-menu").then_some(*id))
        .unwrap();

    let rect = workspace.tree.object(button).unwrap().rect();
    workspace
        .dispatch_pointer(
            EventKind::Click,
            f64::from(rect.x + rect.width / 2.0),
            f64::from(rect.y + rect.height / 2.0),
            Some(1),
        )
        .unwrap();
    assert!(workspace.tree.object(menu).unwrap().visible());

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 1, 0.0, 0.0, false, false)
            .unwrap()
    );
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(menu).unwrap().visible());
}

#[test]
fn session_menu_stays_inside_the_output_at_common_widths() {
    for (width, height) in [(1920.0, 1080.0), (1366.0, 768.0), (800.0, 600.0)] {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        workspace.resize(width, height).unwrap();
        let menu = workspace
            .names
            .iter()
            .find_map(|(id, name)| (name == "session-menu").then_some(*id))
            .unwrap();
        let rect = workspace.tree.object(menu).unwrap().rect();
        assert!(rect.x >= 0.0, "{width}px: {rect:?}");
        assert!(rect.x + rect.width <= width, "{width}px: {rect:?}");
        assert!(rect.y >= 36.0, "{width}px: {rect:?}");
        assert!(rect.y + rect.height <= height, "{width}px: {rect:?}");
    }
}

#[test]
fn lua_minimize_and_cycle_restore_the_window() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 67, 0.0, 0.0, true, false)
            .unwrap()
    );
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(window).unwrap().visible());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "minimized")
            .unwrap(),
        serde_json::json!(true)
    );
    assert_eq!(workspace.tree.focused(), Some(workspace.root));

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 15, 0.0, 0.0, true, false)
            .unwrap()
    );
    assert!(workspace.tree.object(window).unwrap().visible());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "minimized")
            .unwrap(),
        serde_json::json!(false)
    );
    assert_eq!(workspace.tree.focused(), Some(window));
}

#[test]
fn lua_minimize_request_hides_the_window_through_the_default_policy() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);

    assert!(workspace.dispatch_window_minimize_request(window).unwrap());
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(window).unwrap().visible());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "minimized")
            .unwrap(),
        serde_json::json!(true)
    );
    assert_eq!(workspace.tree.focused(), Some(workspace.root));
    assert_eq!(
        workspace.take_visibility_changes(),
        vec![VisibilityChange {
            object: window,
            visible: false,
        }]
    );
}

#[test]
fn lua_visibility_changes_are_queued_once_and_keep_the_last_value() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    let rect = workspace.tree.object(window).unwrap().rect();
    assert!(workspace.take_visibility_changes().is_empty());

    // Alt+F9 minimizes, Alt+Tab brings the window back before the queue is
    // drained. The rect never changes, so this is exactly the same-size
    // transition that a size-only configure dedupe would drop.
    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 67, 0.0, 0.0, true, false)
            .unwrap()
    );
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(window).unwrap().visible());
    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 15, 0.0, 0.0, true, false)
            .unwrap()
    );
    assert!(workspace.tree.object(window).unwrap().visible());
    assert_eq!(workspace.tree.object(window).unwrap().rect(), rect);

    // Only the last value reaches the compositor, once per object.
    assert_eq!(
        workspace.take_visibility_changes(),
        vec![VisibilityChange {
            object: window,
            visible: true,
        }]
    );
    assert!(workspace.take_visibility_changes().is_empty());
}

#[test]
fn visibility_queue_dedupes_by_object_and_ignores_shell_objects() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);

    workspace.note_visibility(window, false);
    workspace.note_visibility(window, true);
    workspace.note_visibility(window, true);
    assert_eq!(
        workspace.take_visibility_changes(),
        vec![VisibilityChange {
            object: window,
            visible: true,
        }]
    );

    // Panels and other shell objects have no client surface to configure.
    let panel = workspace.panel;
    workspace.note_visibility(panel, false);
    assert!(workspace.take_visibility_changes().is_empty());
}

#[test]
fn window_restore_always_queues_an_unchanged_visibility_resync() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    assert!(workspace.take_visibility_changes().is_empty());

    // A restore whose persisted state already matches the tree still has to
    // reach the compositor: an X11 remap or hot reload may carry a stale
    // `_NET_WM_STATE_HIDDEN`/`Suspended` from before.
    workspace.dispatch_window_restore(window).unwrap();
    workspace.dispatch_window_restore(window).unwrap();
    assert!(workspace.tree.object(window).unwrap().visible());
    assert_eq!(
        workspace.take_visibility_changes(),
        vec![VisibilityChange {
            object: window,
            visible: true,
        }]
    );
}

#[test]
fn lua_window_restore_applies_persisted_workspace_and_minimized_state() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    workspace
        .name_object(window, "window:test".to_owned())
        .unwrap();

    workspace
        .set_style_attribute(window, "workspace", serde_json::json!(2))
        .unwrap();
    assert!(workspace.tree.object(window).unwrap().visible());
    workspace.dispatch_window_restore(window).unwrap();
    assert!(!workspace.tree.object(window).unwrap().visible());
    assert_eq!(workspace.tree.focused(), Some(workspace.root));

    workspace
        .set_style_attribute(window, "workspace", serde_json::json!(1))
        .unwrap();
    workspace.dispatch_window_restore(window).unwrap();
    assert!(workspace.tree.object(window).unwrap().visible());

    workspace
        .set_style_attribute(window, "minimized", serde_json::json!(true))
        .unwrap();
    workspace.dispatch_window_restore(window).unwrap();
    assert!(!workspace.tree.object(window).unwrap().visible());
}

#[test]
fn fresh_window_ignores_a_persisted_minimized_override() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    workspace
        .overrides
        .set("window:test", "minimized", serde_json::json!(true));
    let window = opened_window(&mut workspace);
    workspace.assign_window_name(window, "test").unwrap();
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "minimized")
            .unwrap(),
        serde_json::json!(false)
    );
    assert!(workspace.tree.object(window).unwrap().visible());
}

#[test]
fn lua_alt_f4_queues_a_close_request() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 62, 0.0, 0.0, true, false)
            .unwrap()
    );
    settle_animations(&mut workspace);
    assert_eq!(workspace.take_close_requests(), vec![window]);
}

#[test]
fn focusing_a_window_raises_it_above_the_others() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let first = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(100.0, 100.0, 400.0, 300.0),
        )
        .unwrap();
    let second = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(150.0, 150.0, 300.0, 200.0),
        )
        .unwrap();

    workspace.focus_window(first).unwrap();
    workspace.focus_window(second).unwrap();
    assert_eq!(workspace.tree.focused(), Some(second));
    assert!(workspace.tree.object(second).unwrap().z() > workspace.tree.object(first).unwrap().z());

    workspace.focus_window(first).unwrap();
    assert_eq!(workspace.tree.focused(), Some(first));
    assert!(workspace.tree.object(first).unwrap().z() > workspace.tree.object(second).unwrap().z());
}

#[test]
fn lua_window_open_places_focuses_and_queues_close() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(0.0, 0.0, 100.0, 100.0),
        )
        .unwrap();
    workspace.refresh_styles().unwrap();

    workspace.dispatch_window_open(window).unwrap();
    assert_eq!(workspace.tree.focused(), Some(window));
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(100.0, 100.0, 800.0, 600.0)
    );

    assert!(
        workspace
            .dispatch_key(EventKind::KeyDown, 62, 0.0, 0.0, true, false)
            .unwrap()
    );
    settle_animations(&mut workspace);
    assert_eq!(workspace.take_close_requests(), vec![window]);
}

#[test]
fn default_layout_computes_root_and_panel_geometry() {
    let workspace = super::Workspace::new(&desktop()).unwrap();
    assert_eq!(
        workspace.tree.object(workspace.root).unwrap().rect(),
        Rect::new(0.0, 0.0, 1920.0, 1080.0)
    );
    assert_eq!(
        workspace.tree.object(workspace.panel).unwrap().rect(),
        Rect::new(0.0, 0.0, 1920.0, 36.0)
    );
}

#[test]
fn layer_exclusive_zones_are_reserved_by_the_lua_layout() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let top = workspace
        .shell
        .spawn_layer(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(0.0, 0.0, 1920.0, 40.0),
        )
        .unwrap();
    let bottom = workspace
        .shell
        .spawn_layer(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(0.0, 1024.0, 1920.0, 24.0),
        )
        .unwrap();
    for (object, property, value) in [
        (top, "anchors", serde_json::json!("top")),
        (top, "exclusive_zone", serde_json::json!(40)),
        (bottom, "anchors", serde_json::json!("bottom")),
        (bottom, "exclusive_zone", serde_json::json!(24)),
        (bottom, "margin_bottom", serde_json::json!(6)),
    ] {
        workspace
            .set_style_attribute(object, property, value)
            .unwrap();
    }

    let window = opened_window(&mut workspace);
    workspace
        .set_style_attribute(window, "maximized", serde_json::json!(true))
        .unwrap();
    workspace.relayout(1920.0, 1080.0).unwrap();

    let rect = workspace.tree.object(window).unwrap().rect();
    assert_eq!(rect.x, 0.0);
    assert_eq!(rect.y, 48.0);
    assert_eq!(rect.width, 1920.0);
    assert_eq!(rect.height, 1080.0 - 48.0 - 30.0 - 8.0);
}

#[test]
fn resize_runs_the_lua_layout() {
    let source = r#"
            function layout(ctx)
                local rects = {}
                for _, object in ipairs(ctx.objects) do
                    if object.type == "root" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = ctx.height,
                        }
                    elseif object.type == "panel" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = ctx.height - ctx.width / 10,
                            width = ctx.width, height = ctx.width / 10,
                        }
                    end
                end
                return rects
            end
        "#;
    let mut workspace = super::Workspace::with_layout(&desktop(), source).unwrap();
    assert_eq!(
        workspace.tree.object(workspace.panel).unwrap().rect(),
        Rect::new(0.0, 888.0, 1920.0, 192.0)
    );

    workspace.resize(800.0, 600.0).unwrap();

    assert_eq!(
        workspace.tree.object(workspace.root).unwrap().rect(),
        Rect::new(0.0, 0.0, 800.0, 600.0)
    );
    assert_eq!(
        workspace.tree.object(workspace.panel).unwrap().rect(),
        Rect::new(0.0, 520.0, 800.0, 80.0)
    );
}

#[test]
fn failing_layout_leaves_geometry_untouched() {
    let source = r#"
            function layout(ctx)
                if ctx.width < 200 then
                    error("desktop is too narrow")
                end
                local rects = {}
                for _, object in ipairs(ctx.objects) do
                    if object.type == "root" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = ctx.height,
                        }
                    elseif object.type == "panel" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = 32,
                        }
                    end
                end
                return rects
            end
        "#;
    let mut workspace = super::Workspace::with_layout(&desktop(), source).unwrap();
    let root_before = workspace.tree.object(workspace.root).unwrap().rect();
    let panel_before = workspace.tree.object(workspace.panel).unwrap().rect();

    assert!(workspace.resize(100.0, 100.0).is_err());

    assert_eq!(
        workspace.tree.object(workspace.root).unwrap().rect(),
        root_before
    );
    assert_eq!(
        workspace.tree.object(workspace.panel).unwrap().rect(),
        panel_before
    );
}

#[test]
fn lua_layout_can_place_client_windows() {
    let source = r#"
            function layout(ctx)
                local rects = {}
                local windows = {}
                for _, object in ipairs(ctx.objects) do
                    if object.type == "root" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = ctx.height,
                        }
                    elseif object.type == "panel" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = 32,
                        }
                    elseif object.type == "window" then
                        table.insert(windows, object)
                    end
                end
                for index, object in ipairs(windows) do
                    rects[#rects + 1] = {
                        id = object.id,
                        x = 0,
                        y = 32 + (index - 1) * 100,
                        width = ctx.width,
                        height = 100,
                    }
                end
                return rects
            end
        "#;
    let mut workspace = super::Workspace::with_layout(&desktop(), source).unwrap();
    let first = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(10.0, 10.0, 50.0, 50.0),
        )
        .unwrap();
    let second = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(20.0, 20.0, 50.0, 50.0),
        )
        .unwrap();

    workspace.resize(800.0, 600.0).unwrap();

    assert_eq!(
        workspace.tree.object(first).unwrap().rect(),
        Rect::new(0.0, 32.0, 800.0, 100.0)
    );
    assert_eq!(
        workspace.tree.object(second).unwrap().rect(),
        Rect::new(0.0, 132.0, 800.0, 100.0)
    );
}

#[test]
fn resize_updates_root_and_panel_but_keeps_windows() {
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config
        .load(include_str!("../../../../assets/default.lua"))
        .unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    let mut workspace = super::Workspace::new(&desktop).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(50.0, 60.0, 320.0, 200.0),
        )
        .unwrap();

    workspace.resize(1280.0, 720.0).unwrap();

    assert_eq!(
        workspace.tree.object(workspace.root).unwrap().rect(),
        Rect::new(0.0, 0.0, 1280.0, 720.0)
    );
    let panel = workspace.tree.object(workspace.panel).unwrap().rect();
    assert_eq!(panel.width, 1280.0);
    assert_eq!(panel.height, desktop.panel_height);
    assert_eq!(
        workspace.tree.object(window).unwrap().rect(),
        Rect::new(50.0, 60.0, 320.0, 200.0)
    );
    assert!(workspace.resize(0.0, 720.0).is_err());
}

#[test]
fn borders_surround_the_window_without_gaps() {
    let rect = Rect::new(10.0, 20.0, 100.0, 50.0);
    let borders = borders(rect, 2.0);
    assert_eq!(borders[0], Rect::new(10.0, 20.0, 100.0, 2.0));
    assert_eq!(borders[1], Rect::new(10.0, 68.0, 100.0, 2.0));
    assert_eq!(borders[2], Rect::new(10.0, 20.0, 2.0, 50.0));
    assert_eq!(borders[3], Rect::new(108.0, 20.0, 2.0, 50.0));
}

#[test]
fn title_bar_spans_the_top_of_the_window() {
    let rect = Rect::new(10.0, 20.0, 100.0, 50.0);
    assert_eq!(
        window_title_rect(rect, 24.0),
        Rect::new(10.0, 20.0, 100.0, 24.0)
    );
}

#[test]
fn window_chrome_comes_from_lua_draw_not_a_special_scene_branch() {
    use ouroboroswm_renderer::{DrawCommand, MaterialId};

    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(100.0, 100.0, 400.0, 300.0),
        )
        .unwrap();
    workspace
        .shell
        .inspector_mut()
        .set(window, "app_id", json!("kitty"))
        .unwrap();
    workspace.refresh_styles().unwrap();

    let scene = workspace
        .scene(
            &desktop(),
            &[WindowDraw::new(window, None)],
            MaterialId::from_raw(0),
        )
        .unwrap();
    assert!(scene.commands().iter().any(|command| matches!(
        command,
        DrawCommand::Text { text, .. } if text == "kitty"
    )));
    assert!(
        scene
            .commands()
            .iter()
            .filter(|command| matches!(command, DrawCommand::Quad { .. }))
            .count()
            >= 5
    );
}

#[test]
fn a_csd_shadow_window_draws_its_cropped_geometry_and_child_content() {
    use ouroboroswm_renderer::{DrawCommand, MaterialId, TextureId};

    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(100.0, 100.0, 800.0, 600.0),
        )
        .unwrap();
    workspace.refresh_styles().unwrap();

    // Firefox/GTK: an 890x690 toplevel buffer whose visible content is the
    // (45,45,800,600) window geometry; the real UI is a child at the same
    // surface offset.
    let toplevel = TextureId::from_raw(1);
    let child = TextureId::from_raw(2);
    let draw = WindowDraw {
        object: window,
        texture: Some(toplevel),
        buffer_size: Some((890, 690)),
        geometry: Some(Rect::new(45.0, 45.0, 796.0, 568.0)),
        scale: 1.0,
        children: vec![super::ChildDraw {
            texture: child,
            buffer_size: (796, 568),
            offset: (45.0, 45.0),
        }],
    };
    let scene = workspace
        .scene(&desktop(), &[draw], MaterialId::from_raw(0))
        .unwrap();

    let textures: Vec<(TextureId, Rect, Option<Rect>, i32)> = scene
        .commands()
        .iter()
        .filter_map(|command| match command {
            DrawCommand::Texture {
                texture,
                rect,
                source,
                z,
                ..
            } => Some((*texture, *rect, *source, *z)),
            _ => None,
        })
        .collect();
    assert_eq!(
        textures[0].0, toplevel,
        "the toplevel buffer is drawn first"
    );
    assert_eq!(textures[0].1, Rect::new(102.0, 130.0, 796.0, 568.0));
    assert_eq!(
        textures[0].2,
        Some(Rect::new(45.0, 45.0, 796.0, 568.0)),
        "the shadow margin is cropped, not stretched"
    );
    assert_eq!(textures[1].0, child, "then the subsurface content");
    assert_eq!(textures[1].1, Rect::new(102.0, 130.0, 796.0, 568.0));
    assert_eq!(textures[1].2, Some(Rect::new(0.0, 0.0, 796.0, 568.0)));
    assert_eq!(
        textures[0].3, textures[1].3,
        "child content shares the surface z so it stays under the titlebar"
    );
}

#[test]
fn a_child_outside_the_window_geometry_is_clipped_to_the_visible_rect() {
    use ouroboroswm_renderer::{DrawCommand, MaterialId, TextureId};

    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(100.0, 100.0, 800.0, 600.0),
        )
        .unwrap();
    workspace.refresh_styles().unwrap();

    // The child starts 100px left of the visible window. The command must be
    // narrowed to the window and sample only the right part of its buffer.
    let draw = WindowDraw {
        object: window,
        texture: None,
        buffer_size: Some((796, 568)),
        geometry: Some(Rect::new(0.0, 0.0, 796.0, 568.0)),
        scale: 1.0,
        children: vec![super::ChildDraw {
            texture: TextureId::from_raw(3),
            buffer_size: (200, 100),
            offset: (-100.0, 20.0),
        }],
    };
    let scene = workspace
        .scene(&desktop(), &[draw], MaterialId::from_raw(0))
        .unwrap();
    let child = scene
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCommand::Texture { rect, source, .. } => Some((*rect, *source)),
            _ => None,
        })
        .expect("child texture command");
    assert_eq!(child.0, Rect::new(102.0, 150.0, 100.0, 100.0));
    assert_eq!(child.1, Some(Rect::new(100.0, 0.0, 100.0, 100.0)));
}

#[test]
fn persisted_overrides_outrank_the_base_styles() {
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config.load(DEFAULT_LAYOUT).unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();

    let mut overrides = Overrides::default();
    overrides.set("panel", "background", json!("#123456"));
    let workspace = Workspace::with_source(&desktop, DEFAULT_LAYOUT, overrides, None).unwrap();
    assert_eq!(
        workspace.panel_style.get("background"),
        Some(&json!("#123456"))
    );
}

#[test]
fn object_path_keys_keep_legacy_top_level_names_and_nest_by_type() {
    let mut workspace = Workspace::new(&desktop()).unwrap();
    assert_eq!(workspace.object_path_key(workspace.panel).unwrap(), "panel");

    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(10.0, 10.0, 200.0, 150.0),
        )
        .unwrap();
    workspace
        .name_object(window, "window:test".to_owned())
        .unwrap();
    assert_eq!(workspace.object_path_key(window).unwrap(), "window:test");

    let menu = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("menu"))
        .unwrap();
    assert_eq!(
        workspace.object_path_key(menu).unwrap(),
        "panel/button:menu"
    );
}

#[test]
fn persisted_override_by_path_applies_after_rebuild() {
    let workspace = Workspace::new(&desktop()).unwrap();
    let menu = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("menu"))
        .unwrap();
    let key = workspace.object_path_key(menu).unwrap();

    let mut overrides = Overrides::default();
    overrides.set(&key, "background", json!("#010203"));
    let rebuilt = Workspace::with_source(&desktop(), DEFAULT_LAYOUT, overrides, None).unwrap();
    let menu = rebuilt
        .tree
        .preorder()
        .into_iter()
        .find(|id| rebuilt.object_name(*id) == Some("menu"))
        .unwrap();
    assert_eq!(
        rebuilt
            .shell
            .inspector()
            .get_computed(menu, "background")
            .unwrap(),
        json!("#010203")
    );
}

#[test]
fn persisted_legacy_name_override_still_applies() {
    let mut overrides = Overrides::default();
    overrides.set("menu", "background", json!("#040506"));
    let rebuilt = Workspace::with_source(&desktop(), DEFAULT_LAYOUT, overrides, None).unwrap();
    let menu = rebuilt
        .tree
        .preorder()
        .into_iter()
        .find(|id| rebuilt.object_name(*id) == Some("menu"))
        .unwrap();
    assert_eq!(
        rebuilt
            .shell
            .inspector()
            .get_computed(menu, "background")
            .unwrap(),
        json!("#040506")
    );
}

#[test]
fn inspector_writes_the_path_key_and_drops_the_legacy_name() {
    let mut overrides = Overrides::default();
    overrides.set("menu", "background", json!("#040506"));
    let mut workspace =
        Workspace::with_source(&desktop(), DEFAULT_LAYOUT, overrides, None).unwrap();
    let menu = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some("menu"))
        .unwrap();

    workspace
        .set_style_attribute(menu, "background", json!("#0a0b0c"))
        .unwrap();
    let key = workspace.object_path_key(menu).unwrap();
    assert_eq!(
        workspace
            .overrides()
            .get(&key)
            .and_then(|properties| properties.get("background")),
        Some(&json!("#0a0b0c"))
    );
    assert!(workspace.overrides().get("menu").is_none());
}

#[test]
fn inspector_edit_is_recorded_for_autosave() {
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config.load(DEFAULT_LAYOUT).unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    let mut workspace = Workspace::new(&desktop).unwrap();

    workspace
        .set_style_attribute(workspace.panel, "background", json!("#abcdef"))
        .unwrap();
    assert_eq!(
        workspace.panel_style.get("background"),
        Some(&json!("#abcdef"))
    );
    assert_eq!(
        workspace
            .overrides()
            .get("panel")
            .and_then(|properties| properties.get("background")),
        Some(&json!("#abcdef"))
    );
}

#[test]
fn inspector_reset_returns_the_selected_attribute_to_the_cascade() {
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config.load(DEFAULT_LAYOUT).unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    let mut workspace = Workspace::new(&desktop).unwrap();
    workspace
        .set_inspector_attribute(workspace.panel, "background", json!("#abcdef"))
        .unwrap();
    workspace.refresh_inspector().unwrap();

    let panel = workspace.panel;
    let object_index = workspace
        .inspector
        .as_ref()
        .unwrap()
        .objects
        .iter()
        .position(|object| *object == panel)
        .unwrap();
    let attribute_index = workspace
        .attribute_names(panel)
        .iter()
        .position(|name| name == "background")
        .unwrap();
    let inspector = workspace.inspector.as_mut().unwrap();
    inspector.object_index = object_index;
    inspector.attribute_index = attribute_index;

    assert!(workspace.reset_selected().unwrap());
    assert_eq!(
        workspace.panel_style.get("background"),
        Some(&json!("#1e1e2e"))
    );
    assert!(
        workspace
            .overrides()
            .get("panel")
            .and_then(|properties| properties.get("background"))
            .is_none()
    );
}

#[test]
fn invalid_inspector_value_is_rejected_before_any_state_change() {
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config.load(DEFAULT_LAYOUT).unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    let mut workspace = Workspace::new(&desktop).unwrap();
    let panel = workspace.panel;
    let before = workspace.panel_style.get("background").cloned();

    let error = workspace
        .set_inspector_attribute(panel, "background", json!("#zzzzzz"))
        .unwrap_err();
    assert!(error.to_string().contains("invalid `background`"));
    assert_eq!(workspace.panel_style.get("background").cloned(), before);
    assert!(workspace.history.is_empty());
    assert!(
        workspace
            .overrides()
            .get("panel")
            .and_then(|properties| properties.get("background"))
            .is_none()
    );
}

#[test]
fn autosave_writes_overrides_to_the_sidecar_file() {
    let dir = std::env::temp_dir().join(format!("ouroboroswm-autosave-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("user.json");

    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config.load(DEFAULT_LAYOUT).unwrap();
    let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    let mut workspace = Workspace::with_source(
        &desktop,
        DEFAULT_LAYOUT,
        Overrides::default(),
        Some(path.clone()),
    )
    .unwrap();
    workspace
        .set_style_attribute(workspace.panel, "background", json!("#0f0f0f"))
        .unwrap();
    workspace.save_overrides_now().unwrap();

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved.get("version"), Some(&json!(1)));
    assert_eq!(
        saved
            .get("values")
            .and_then(|values| values.get("panel"))
            .and_then(|panel| panel.get("background")),
        Some(&json!("#0f0f0f"))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn inspector_toggles_and_lists_every_bound_object() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();

    assert!(!workspace.inspector_visible());
    assert!(workspace.handle_inspector_key(88, false).unwrap());
    assert!(workspace.inspector_visible());

    let inspector = workspace.inspector.as_ref().unwrap();
    assert!(inspector.objects.contains(&workspace.panel));
    assert!(!inspector.objects.contains(&inspector.object));

    assert!(workspace.handle_inspector_key(1, false).unwrap());
    assert!(!workspace.inspector_visible());
}

#[test]
fn inspector_toggle_adds_high_z_scene_commands() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    let material = ouroboroswm_renderer::MaterialId::from_raw(0);
    let hidden = workspace.scene(&desktop, &[], material).unwrap();
    let hidden_count = hidden.commands().len();

    workspace.handle_inspector_key(88, false).unwrap();
    let visible = workspace.scene(&desktop, &[], material).unwrap();

    assert!(visible.commands().len() > hidden_count);
    assert!(
        visible
            .commands()
            .iter()
            .map(ouroboroswm_renderer::DrawCommand::z)
            .max()
            .is_some_and(|z| z >= 40_000)
    );
}

#[test]
fn inspector_renders_over_the_desktop() {
    let desktop = desktop();
    let mut demo = super::Demo::build(&desktop).unwrap();
    demo.workspace.handle_inspector_key(88, false).unwrap();
    let frame = match demo.render(&desktop) {
        Ok(frame) => frame,
        Err(error) => {
            eprintln!("skipping Vulkan inspector render: {error}");
            return;
        }
    };
    let pixel = frame.pixel_rgba(1900, 100).expect("in-bounds pixel");
    assert_ne!(pixel, [0x11, 0x11, 0x11, 255]);
}

#[test]
fn inspector_pointer_selects_object_and_attribute_rows() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    workspace.handle_inspector_key(88, false).unwrap();

    let panel_index = workspace
        .inspector
        .as_ref()
        .unwrap()
        .objects
        .iter()
        .position(|id| *id == workspace.panel)
        .unwrap();
    let list = workspace.inspector.as_ref().unwrap().list;
    let list_rect = workspace.tree.object(list).unwrap().rect();
    let row_y = list_rect.y + ((panel_index + 1) as f32 + 0.5) * super::INSPECTOR_LINE_HEIGHT;
    assert!(
        workspace
            .handle_inspector_pointer(f64::from(list_rect.x) + 8.0, f64::from(row_y))
            .unwrap()
    );
    assert_eq!(
        workspace.inspector.as_ref().unwrap().object_index,
        panel_index
    );

    let details = workspace.inspector.as_ref().unwrap().details;
    let details_rect = workspace.tree.object(details).unwrap().rect();
    let names = workspace.attribute_names(workspace.panel);
    let background = names.iter().position(|name| name == "background").unwrap();
    let attribute_y = details_rect.y + (background as f32 + 2.5) * super::INSPECTOR_LINE_HEIGHT;
    workspace
        .handle_inspector_pointer(f64::from(details_rect.x) + 8.0, f64::from(attribute_y))
        .unwrap();
    assert_eq!(
        workspace.inspector.as_ref().unwrap().attribute_index,
        background
    );

    // Clicks outside the overlay are not consumed.
    assert!(!workspace.handle_inspector_pointer(1.0, 1000.0).unwrap());
}

#[test]
fn inspector_text_editor_commits_string_attributes() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(10.0, 10.0, 200.0, 150.0),
        )
        .unwrap();
    workspace
        .name_object(window, "window:test".to_owned())
        .unwrap();
    workspace.refresh_inspector().unwrap();
    workspace.handle_inspector_key(88, false).unwrap();

    let window_index = workspace
        .inspector
        .as_ref()
        .unwrap()
        .objects
        .iter()
        .position(|id| *id == window)
        .unwrap();
    let title_index = workspace
        .attribute_names(window)
        .iter()
        .position(|name| name == "title")
        .unwrap();
    {
        let inspector = workspace.inspector.as_mut().unwrap();
        inspector.object_index = window_index;
        inspector.attribute_index = title_index;
    }

    assert!(workspace.handle_inspector_key(28, false).unwrap());
    assert!(workspace.inspector_editing());
    workspace
        .inspector
        .as_mut()
        .unwrap()
        .editing
        .as_mut()
        .unwrap()
        .buffer
        .clear();
    workspace.handle_inspector_text('h').unwrap();
    workspace.handle_inspector_text('i').unwrap();
    assert!(
        workspace
            .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
            .unwrap()
    );

    assert!(!workspace.inspector_editing());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "title")
            .unwrap(),
        json!("hi")
    );
    assert_eq!(
        workspace
            .overrides()
            .get("window:test")
            .and_then(|properties| properties.get("title")),
        Some(&json!("hi"))
    );
}

#[test]
fn inspector_number_editor_rejects_invalid_input() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(10.0, 10.0, 200.0, 150.0),
        )
        .unwrap();
    workspace.refresh_inspector().unwrap();
    workspace.handle_inspector_key(88, false).unwrap();

    let window_index = workspace
        .inspector
        .as_ref()
        .unwrap()
        .objects
        .iter()
        .position(|id| *id == window)
        .unwrap();
    let width_index = workspace
        .attribute_names(window)
        .iter()
        .position(|name| name == "border_width")
        .unwrap();
    {
        let inspector = workspace.inspector.as_mut().unwrap();
        inspector.object_index = window_index;
        inspector.attribute_index = width_index;
    }

    assert!(workspace.handle_inspector_key(28, false).unwrap());
    {
        let edit = workspace
            .inspector
            .as_mut()
            .unwrap()
            .editing
            .as_mut()
            .unwrap();
        edit.buffer.clear();
        edit.buffer.push_str("not-a-number");
    }
    workspace
        .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
        .unwrap();
    assert!(workspace.inspector_editing());
    assert!(
        workspace
            .inspector
            .as_ref()
            .unwrap()
            .editing
            .as_ref()
            .unwrap()
            .error
            .is_some()
    );

    {
        let edit = workspace
            .inspector
            .as_mut()
            .unwrap()
            .editing
            .as_mut()
            .unwrap();
        edit.buffer.clear();
        edit.buffer.push_str("6.5");
    }
    workspace
        .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
        .unwrap();
    assert!(!workspace.inspector_editing());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "border_width")
            .unwrap(),
        json!(6.5)
    );
}

#[test]
fn inspector_color_editor_commits_hex_and_persists_it() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    workspace.handle_inspector_key(88, false).unwrap();

    let panel_index = workspace
        .inspector
        .as_ref()
        .unwrap()
        .objects
        .iter()
        .position(|id| *id == workspace.panel)
        .unwrap();
    let names = workspace.attribute_names(workspace.panel);
    let background = names.iter().position(|name| name == "background").unwrap();
    {
        let inspector = workspace.inspector.as_mut().unwrap();
        inspector.object_index = panel_index;
        inspector.attribute_index = background;
    }

    // Enter opens a text editor for colors instead of cycling a palette.
    assert!(workspace.handle_inspector_key(28, false).unwrap());
    assert!(workspace.inspector_editing());

    {
        let edit = workspace
            .inspector
            .as_mut()
            .unwrap()
            .editing
            .as_mut()
            .unwrap();
        edit.buffer.clear();
        edit.buffer.push_str("zzz");
    }
    workspace
        .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
        .unwrap();
    assert!(workspace.inspector_editing());
    assert!(
        workspace
            .inspector
            .as_ref()
            .unwrap()
            .editing
            .as_ref()
            .unwrap()
            .error
            .is_some()
    );

    {
        let edit = workspace
            .inspector
            .as_mut()
            .unwrap()
            .editing
            .as_mut()
            .unwrap();
        edit.buffer.clear();
        edit.buffer.push_str("0AFF0A");
    }
    workspace
        .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
        .unwrap();
    assert!(!workspace.inspector_editing());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(workspace.panel, "background")
            .unwrap(),
        json!("#0aff0a")
    );
    assert_eq!(
        workspace
            .overrides()
            .get("panel")
            .and_then(|properties| properties.get("background")),
        Some(&json!("#0aff0a"))
    );
}

#[test]
fn inspector_hierarchy_collapses_and_expands_descendants() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    workspace.handle_inspector_key(88, false).unwrap();

    let child = *workspace
        .tree
        .children(workspace.panel)
        .unwrap()
        .first()
        .unwrap();
    let panel_index = workspace
        .inspector
        .as_ref()
        .unwrap()
        .objects
        .iter()
        .position(|id| *id == workspace.panel)
        .unwrap();
    workspace.inspector.as_mut().unwrap().object_index = panel_index;

    assert!(workspace.handle_inspector_key(57, false).unwrap());
    assert!(
        workspace
            .inspector
            .as_ref()
            .unwrap()
            .collapsed
            .contains(&workspace.panel)
    );
    assert!(
        !workspace
            .inspector
            .as_ref()
            .unwrap()
            .objects
            .contains(&child)
    );

    assert!(workspace.handle_inspector_key(57, false).unwrap());
    assert!(
        workspace
            .inspector
            .as_ref()
            .unwrap()
            .objects
            .contains(&child)
    );
}

#[test]
fn inspector_toggles_source_and_computed_details() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    workspace.handle_inspector_key(88, false).unwrap();
    let details = workspace.inspector.as_ref().unwrap().details;

    let source = workspace
        .shell
        .inspector()
        .get(details, "content")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    assert!(source.contains("SOURCE"));

    assert!(workspace.handle_inspector_key(46, false).unwrap());
    let computed = workspace
        .shell
        .inspector()
        .get(details, "content")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    assert!(computed.contains("COMPUTED"));
    assert!(
        workspace
            .shell
            .inspector()
            .get(
                workspace.inspector.as_ref().unwrap().object,
                "show_computed"
            )
            .unwrap()
            .as_bool()
            .unwrap()
    );

    assert!(workspace.handle_inspector_key(46, false).unwrap());
    let source_again = workspace.shell.inspector().get(details, "content").unwrap();
    assert!(source_again.as_str().unwrap().contains("SOURCE"));
}

#[test]
fn inspector_undo_and_redo_restore_the_previous_source_value() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    workspace.handle_inspector_key(88, false).unwrap();

    workspace
        .set_inspector_attribute(workspace.panel, "background", json!("#abcdef"))
        .unwrap();
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(workspace.panel, "background")
            .unwrap(),
        json!("#abcdef")
    );
    assert_eq!(
        workspace
            .overrides()
            .get("panel")
            .and_then(|properties| properties.get("background")),
        Some(&json!("#abcdef"))
    );

    assert!(workspace.handle_inspector_key(44, true).unwrap());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(workspace.panel, "background")
            .unwrap(),
        json!("#1e1e2e")
    );
    assert!(
        workspace
            .overrides()
            .get("panel")
            .and_then(|properties| properties.get("background"))
            .is_none()
    );

    assert!(workspace.handle_inspector_key(21, true).unwrap());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(workspace.panel, "background")
            .unwrap(),
        json!("#abcdef")
    );
    assert_eq!(
        workspace
            .overrides()
            .get("panel")
            .and_then(|properties| properties.get("background")),
        Some(&json!("#abcdef"))
    );
}

#[test]
fn inspector_filter_limits_the_object_list_and_accepts_text() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    workspace.handle_inspector_key(88, false).unwrap();
    let clock = workspace
        .names
        .iter()
        .find_map(|(id, name)| (name == "clock").then_some(*id))
        .unwrap();

    assert!(workspace.begin_filter().unwrap());
    for character in "clock".chars() {
        workspace.handle_inspector_filter_text(character).unwrap();
    }
    assert_eq!(workspace.inspector.as_ref().unwrap().filter, "clock");
    assert_eq!(workspace.inspector.as_ref().unwrap().objects, vec![clock]);

    workspace.inspector.as_mut().unwrap().filter.clear();
    workspace.refresh_inspector().unwrap();
    assert!(workspace.inspector.as_ref().unwrap().objects.len() > 1);
}

#[test]
fn hiding_the_inspector_stops_filter_typing() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    workspace.handle_inspector_key(88, false).unwrap();
    assert!(workspace.begin_filter().unwrap());
    assert!(workspace.inspector_filtering());

    workspace.handle_inspector_key(88, false).unwrap();
    assert!(!workspace.inspector_visible());
    assert!(!workspace.inspector_filtering());
    assert!(!workspace.inspector_typing());
}

#[test]
fn inspector_wheel_scroll_moves_the_visible_window() {
    let desktop = desktop();
    let mut workspace = Workspace::new(&desktop).unwrap();
    for index in 0..60 {
        workspace
            .shell
            .spawn_text(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(0.0, 40.0 + index as f32, 100.0, 20.0),
            )
            .unwrap();
    }
    workspace.refresh_inspector().unwrap();
    workspace.handle_inspector_key(88, false).unwrap();
    assert_eq!(workspace.inspector.as_ref().unwrap().list_start, 0);

    assert!(workspace.handle_inspector_scroll(5.0).unwrap());
    assert_eq!(workspace.inspector.as_ref().unwrap().list_start, 5);
    assert!(workspace.handle_inspector_scroll(-100.0).unwrap());
    assert_eq!(workspace.inspector.as_ref().unwrap().list_start, 0);
}

#[test]
fn inspector_undo_limit_is_configurable_and_bounded() {
    assert_eq!(undo_limit_from(None), 128);
    assert_eq!(undo_limit_from(Some("")), 128);
    assert_eq!(undo_limit_from(Some("0")), 128);
    assert_eq!(undo_limit_from(Some("32")), 32);
    assert_eq!(undo_limit_from(Some("999999")), 10_000);
}

fn ticker_source(handler: &str) -> String {
    format!(
        r##"
        function ui()
            wm.type("ticker", {{
                attributes = {{
                    {{ name = "phase", kind = "float", default = 0 }},
                }},
                on_frame = {handler},
            }})
            wm.spawn("ticker", nil, {{
                name = "ticker",
                rect = {{ x = 0, y = 0, width = 10, height = 10 }},
            }})
        end
        function layout(ctx) return {{}} end
    "##
    )
}

fn ticker_phase(workspace: &Workspace, name: &str) -> f64 {
    let object = workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| workspace.object_name(*id) == Some(name))
        .unwrap();
    workspace
        .styles
        .effective(object)
        .unwrap()
        .get("phase")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(-1.0)
}

#[test]
fn request_frame_rearms_a_finished_window_animation() {
    use std::time::{Duration, Instant};

    let source = r##"
        function ui()
            wm.behavior("window", {
                on_window_open = function(self, event)
                    return {
                        effects = {
                            wm.effect.rect(self.id, { x = 0, y = 0, width = 100, height = 100 }),
                            wm.effect.request_frame(self.id),
                            wm.effect.set(self.id, "opacity", 0),
                        },
                    }
                end,
                on_frame = function(self, event)
                    local phase = (self.attributes.opacity or 0) + event.dt_ms
                    if phase >= 30 then
                        return { stop = true, effects = { wm.effect.set(self.id, "opacity", phase) } }
                    end
                    return { effects = { wm.effect.set(self.id, "opacity", phase) } }
                end,
            })
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let window = opened_window(&mut workspace);
    let phase = |workspace: &Workspace| {
        workspace
            .shell
            .inspector()
            .get_computed(window, "opacity")
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(-1.0)
    };

    let start = Instant::now();
    assert!(workspace.tick_frame(start));
    assert_eq!(phase(&workspace), 0.0);
    assert!(workspace.tick_frame(start + Duration::from_millis(20)));
    assert_eq!(phase(&workspace), 20.0);
    assert!(workspace.tick_frame(start + Duration::from_millis(50)));
    assert_eq!(phase(&workspace), 50.0);
    assert!(!workspace.animations_active(Instant::now()));

    workspace.dispatch_window_open(window).unwrap();
    assert!(workspace.animations_active(Instant::now()));
    assert!(workspace.tick_frame(start + Duration::from_millis(60)));
    assert_eq!(phase(&workspace), 0.0);
    assert!(workspace.tick_frame(start + Duration::from_millis(80)));
    assert_eq!(phase(&workspace), 20.0);
}

#[test]
fn on_frame_uses_real_elapsed_time_and_stops_when_idle() {
    use std::time::{Duration, Instant};

    let source = ticker_source(
        r##"function(self, event)
            local phase = (self.attributes.phase or 0) + event.dt_ms
            if phase >= 60 then
                return { stop = true, effects = { wm.effect.set(self.id, "phase", phase) } }
            end
            return { effects = { wm.effect.set(self.id, "phase", phase) } }
        end"##,
    );
    let mut workspace = Workspace::with_layout(&desktop(), &source).unwrap();
    assert!(workspace.animations_active(std::time::Instant::now()));

    let start = Instant::now();
    assert!(workspace.tick_frame(start));
    assert_eq!(ticker_phase(&workspace, "ticker"), 0.0);
    assert!(workspace.tick_frame(start + Duration::from_millis(20)));
    assert_eq!(ticker_phase(&workspace, "ticker"), 20.0);
    assert!(workspace.tick_frame(start + Duration::from_millis(50)));
    assert_eq!(ticker_phase(&workspace, "ticker"), 50.0);
    assert!(workspace.tick_frame(start + Duration::from_millis(80)));
    assert_eq!(ticker_phase(&workspace, "ticker"), 80.0);
    assert!(!workspace.animations_active(std::time::Instant::now()));
    assert!(!workspace.tick_frame(start + Duration::from_millis(200)));
    assert_eq!(ticker_phase(&workspace, "ticker"), 80.0);
}

#[test]
fn frame_interval_throttles_dispatch_without_stopping_the_animation() {
    use std::time::{Duration, Instant};

    let source = r##"
        function ui()
            wm.type("ticker", {
                attributes = {
                    { name = "phase", kind = "float", default = 0 },
                },
                frame_interval = 33,
                on_frame = function(self, event)
                    return { effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + event.dt_ms) } }
                end,
            })
            wm.spawn("ticker", nil, {
                name = "ticker",
                rect = { x = 0, y = 0, width = 10, height = 10 },
            })
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let start = Instant::now();

    assert!(workspace.tick_frame(start));
    assert_eq!(ticker_phase(&workspace, "ticker"), 0.0);
    assert!(!workspace.animations_active(start + Duration::from_millis(10)));
    assert!(!workspace.tick_frame(start + Duration::from_millis(10)));
    assert_eq!(ticker_phase(&workspace, "ticker"), 0.0);

    assert!(workspace.animations_active(start + Duration::from_millis(33)));
    assert!(workspace.tick_frame(start + Duration::from_millis(33)));
    assert_eq!(ticker_phase(&workspace, "ticker"), 33.0);
    assert!(!workspace.tick_frame(start + Duration::from_millis(60)));
    assert_eq!(ticker_phase(&workspace, "ticker"), 33.0);
}

#[test]
fn on_frame_false_runs_once_and_does_not_rearm() {
    use std::time::{Duration, Instant};

    let source = ticker_source(
        r##"function(self, event)
            return { stop = true, effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + 1) } }
        end"##,
    );
    let mut workspace = Workspace::with_layout(&desktop(), &source).unwrap();
    let start = Instant::now();

    assert!(workspace.tick_frame(start));
    assert_eq!(ticker_phase(&workspace, "ticker"), 1.0);
    assert!(!workspace.animations_active(std::time::Instant::now()));
    assert!(!workspace.tick_frame(start + Duration::from_millis(16)));
    assert_eq!(ticker_phase(&workspace, "ticker"), 1.0);
}

#[test]
fn on_frame_errors_isolate_to_the_failing_object() {
    use std::time::{Duration, Instant};

    let source = r##"
        function ui()
            wm.type("ticker", {
                attributes = {
                    { name = "phase", kind = "float", default = 0 },
                },
            })
            wm.spawn("ticker", nil, {
                name = "bad",
                rect = { x = 0, y = 0, width = 10, height = 10 },
                on_frame = function(self, event) error("frame boom") end,
            })
            wm.spawn("ticker", nil, {
                name = "good",
                rect = { x = 0, y = 12, width = 10, height = 10 },
                on_frame = function(self, event)
                    return { effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + event.dt_ms) } }
                end,
            })
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let start = Instant::now();

    assert!(workspace.tick_frame(start));
    assert_eq!(ticker_phase(&workspace, "bad"), 0.0);
    assert_eq!(ticker_phase(&workspace, "good"), 0.0);
    assert!(workspace.animations_active(std::time::Instant::now()));

    assert!(workspace.tick_frame(start + Duration::from_millis(16)));
    assert_eq!(ticker_phase(&workspace, "bad"), 0.0);
    assert_eq!(ticker_phase(&workspace, "good"), 16.0);
}

fn timer_source(interval: u64, handler: &str) -> String {
    format!(
        r##"
        function ui()
            wm.type("ticker", {{
                attributes = {{
                    {{ name = "phase", kind = "float", default = 0 }},
                }},
                timer_interval = {interval},
                on_timer = {handler},
            }})
            wm.spawn("ticker", nil, {{
                name = "ticker",
                rect = {{ x = 0, y = 0, width = 10, height = 10 }},
            }})
        end
        function layout(ctx) return {{}} end
    "##
    )
}

fn assert_phase(workspace: &Workspace, name: &str, expected: f64) {
    let phase = ticker_phase(workspace, name);
    assert!(
        (phase - expected).abs() < 0.5,
        "{name} phase {phase}, expected {expected}"
    );
}

#[test]
fn timers_gate_frames_by_interval_and_first_tick_reports_the_interval() {
    use std::time::{Duration, Instant};

    let source = timer_source(
        1000,
        r##"function(self, event)
            return { effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + event.dt_ms) } }
        end"##,
    );
    let mut workspace = Workspace::with_layout(&desktop(), &source).unwrap();
    assert!(workspace.behavior.has_timer_handlers());
    assert!(!workspace.animations_active(std::time::Instant::now()));

    // The first check only asks for one frame: it arms the timer without
    // dispatching it, so startup does not run the handler early.
    let start = Instant::now();
    assert!(workspace.timers_active(start));
    assert!(!workspace.tick_timers(start));
    assert_phase(&workspace, "ticker", 0.0);

    // 500 ms later the timer is not due: no frame and no dispatch.
    assert!(!workspace.timers_active(start + Duration::from_millis(500)));
    assert!(!workspace.tick_timers(start + Duration::from_millis(500)));
    assert_phase(&workspace, "ticker", 0.0);

    // Due: exactly one dispatch. The first tick reports the interval.
    assert!(workspace.timers_active(start + Duration::from_millis(1000)));
    assert!(workspace.tick_timers(start + Duration::from_millis(1000)));
    assert_phase(&workspace, "ticker", 1000.0);

    // The next deadline is another second away.
    assert!(!workspace.timers_active(start + Duration::from_millis(1500)));
    assert!(!workspace.tick_timers(start + Duration::from_millis(1999)));
    assert!(workspace.tick_timers(start + Duration::from_millis(2000)));
    assert_phase(&workspace, "ticker", 2000.0);
    assert!(!workspace.animations_active(std::time::Instant::now()));
}

#[test]
fn next_wakeup_reports_the_earliest_timer_deadline() {
    use std::time::{Duration, Instant};

    let source = timer_source(
        1000,
        r##"function(self, event)
            return { effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + 1) } }
        end"##,
    );
    let mut workspace = Workspace::with_layout(&desktop(), &source).unwrap();
    let start = Instant::now();
    assert!(workspace.next_wakeup().is_none());

    assert!(!workspace.tick_timers(start));
    assert_eq!(
        workspace.next_wakeup(),
        Some(start + Duration::from_millis(1000))
    );

    workspace.tick_timers(start + Duration::from_millis(1000));
    assert_eq!(
        workspace.next_wakeup(),
        Some(start + Duration::from_millis(2000))
    );
}

#[test]
fn timer_stop_disarms_the_object_until_reload() {
    use std::time::{Duration, Instant};

    let source = timer_source(
        1000,
        r##"function(self, event)
            return { stop = true, effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + 1) } }
        end"##,
    );
    let mut workspace = Workspace::with_layout(&desktop(), &source).unwrap();
    let start = Instant::now();
    assert!(!workspace.tick_timers(start));

    assert!(workspace.tick_timers(start + Duration::from_millis(1000)));
    assert_phase(&workspace, "ticker", 1.0);
    assert!(!workspace.timers_active(start + Duration::from_millis(1000)));
    assert!(!workspace.tick_timers(start + Duration::from_millis(2000)));
    assert_phase(&workspace, "ticker", 1.0);
}

#[test]
fn timer_errors_isolate_to_the_failing_object() {
    use std::time::{Duration, Instant};

    let source = r##"
        function ui()
            wm.type("ticker", {
                attributes = {
                    { name = "phase", kind = "float", default = 0 },
                },
                timer_interval = 1000,
            })
            wm.spawn("ticker", nil, {
                name = "bad",
                rect = { x = 0, y = 0, width = 10, height = 10 },
                on_timer = function(self, event) error("timer boom") end,
            })
            wm.spawn("ticker", nil, {
                name = "good",
                rect = { x = 0, y = 12, width = 10, height = 10 },
                on_timer = function(self, event)
                    return { effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + event.dt_ms) } }
                end,
            })
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let start = Instant::now();
    assert!(!workspace.tick_timers(start));

    assert!(workspace.tick_timers(start + Duration::from_millis(1000)));
    assert_phase(&workspace, "bad", 0.0);
    assert_phase(&workspace, "good", 1000.0);

    // Only the good timer is still armed and due at its next deadline.
    assert!(workspace.timers_active(start + Duration::from_millis(2000)));
    assert!(workspace.tick_timers(start + Duration::from_millis(2000)));
    assert_phase(&workspace, "bad", 0.0);
    assert_phase(&workspace, "good", 2000.0);
}

#[test]
fn timers_are_rearmed_when_a_new_object_appears() {
    use std::time::{Duration, Instant};

    let source = timer_source(1000, "function(self, event) return nil end");
    let mut workspace = Workspace::with_layout(&desktop(), &source).unwrap();
    let start = Instant::now();
    assert!(!workspace.tick_timers(start));
    assert!(!workspace.timers_active(start + Duration::from_millis(100)));

    // Spawning any object grows the tree; the next check asks for a frame that
    // scans for new timer targets without turning idle time into animation.
    workspace
        .shell
        .spawn_text(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(0.0, 40.0, 10.0, 10.0),
        )
        .unwrap();
    assert!(workspace.timers_active(start + Duration::from_millis(100)));
    assert!(!workspace.tick_timers(start + Duration::from_millis(100)));
    assert!(!workspace.timers_active(start + Duration::from_millis(100)));
}

fn image_source(fit: &str) -> String {
    format!(
        r##"
        function ui()
            wm.image("wallpaper", "builtin:wallpaper")
            wm.type("card", {{ attributes = {{}} }})
            wm.spawn("card", nil, {{
                name = "card",
                rect = {{ x = 10, y = 20, width = 200, height = 100 }},
            }})
            wm.style("user", "card", {{
                background = "#101010",
                background_image = "wallpaper",
                background_fit = "{fit}",
            }})
        end
        function layout(ctx) return {{}} end
    "##
    )
}

fn scene_of(workspace: &Workspace, desktop: &DesktopConfig) -> ouroboroswm_renderer::Scene {
    workspace
        .scene(desktop, &[], ouroboroswm_renderer::MaterialId::from_raw(0))
        .unwrap()
}

fn textures(scene: &ouroboroswm_renderer::Scene) -> Vec<(Rect, i32)> {
    scene
        .commands()
        .iter()
        .filter_map(|command| match command {
            ouroboroswm_renderer::DrawCommand::Texture { rect, z, .. } => Some((*rect, *z)),
            _ => None,
        })
        .collect()
}

#[test]
fn background_image_uses_stretch_and_contain_geometry() {
    use ouroboroswm_renderer::TextureId;

    let mut workspace = Workspace::with_layout(&desktop(), &image_source("stretch")).unwrap();
    workspace
        .image_ids
        .insert("wallpaper".to_owned(), Some(TextureId::from_raw(9)));
    let scene = scene_of(&workspace, &desktop());
    assert!(
        textures(&scene).contains(&(Rect::new(10.0, 20.0, 200.0, 100.0), 10)),
        "stretch must fill the object rect"
    );

    let mut workspace = Workspace::with_layout(&desktop(), &image_source("contain")).unwrap();
    workspace
        .image_ids
        .insert("wallpaper".to_owned(), Some(TextureId::from_raw(9)));
    let scene = scene_of(&workspace, &desktop());
    let (rect, _) = textures(&scene)[0];
    // 256x144 inside 200x100 -> scale 100/144, centred horizontally.
    let expected_width = 256.0 * 100.0 / 144.0;
    assert!((rect.width - expected_width).abs() < 0.01, "{rect:?}");
    assert!((rect.height - 100.0).abs() < 0.01, "{rect:?}");
    assert!((rect.y - 20.0).abs() < 0.01, "{rect:?}");
    assert!((rect.x - (10.0 + (200.0 - expected_width) / 2.0)).abs() < 0.01);
}

#[test]
fn background_fit_tile_falls_back_to_stretch() {
    use ouroboroswm_renderer::TextureId;

    let mut workspace = Workspace::with_layout(&desktop(), &image_source("tile")).unwrap();
    workspace
        .image_ids
        .insert("wallpaper".to_owned(), Some(TextureId::from_raw(9)));
    let scene = scene_of(&workspace, &desktop());
    assert!(textures(&scene).contains(&(Rect::new(10.0, 20.0, 200.0, 100.0), 10)));
}

#[test]
fn background_image_missing_falls_back_to_the_background_colour() {
    let workspace = Workspace::with_layout(&desktop(), &image_source("stretch")).unwrap();
    let scene = scene_of(&workspace, &desktop());
    assert!(textures(&scene).is_empty());
    assert!(scene.commands().iter().any(|command| matches!(
        command,
        ouroboroswm_renderer::DrawCommand::Quad { rect, .. }
            if *rect == Rect::new(10.0, 20.0, 200.0, 100.0)
    )));
}

#[test]
fn icon_asset_is_drawn_left_aligned_at_sixteen_pixels() {
    use ouroboroswm_renderer::TextureId;

    let source = r##"
        function ui()
            wm.image("wallpaper", "builtin:wallpaper")
            wm.spawn("icon", nil, {
                name = "icon",
                rect = { x = 0, y = 0, width = 100, height = 40 },
                attributes = { source = "wallpaper" },
            })
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    workspace
        .image_ids
        .insert("wallpaper".to_owned(), Some(TextureId::from_raw(4)));
    let scene = scene_of(&workspace, &desktop());
    assert_eq!(
        textures(&scene),
        vec![(Rect::new(4.0, 12.0, 16.0, 16.0), 11)]
    );
}

#[test]
fn object_material_resolves_and_falls_back_to_the_default() {
    use ouroboroswm_renderer::{DrawCommand, MaterialId};

    let source = r##"
        function ui()
            wm.type("card", { attributes = {} })
            wm.spawn("card", nil, {
                name = "card",
                rect = { x = 0, y = 0, width = 40, height = 20 },
            })
            wm.style("user", "card", { background = "#112233", material = "fancy" })
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let basic = MaterialId::from_raw(0);
    let background_material = |workspace: &Workspace| {
        scene_of(workspace, &desktop())
            .commands()
            .iter()
            .find_map(|command| match command {
                DrawCommand::Quad { rect, material, .. }
                    if *rect == Rect::new(0.0, 0.0, 40.0, 20.0) =>
                {
                    Some(*material)
                }
                _ => None,
            })
            .expect("card background quad")
    };

    assert_eq!(background_material(&workspace), basic);

    workspace
        .material_ids
        .insert("fancy".to_owned(), Some(MaterialId::from_raw(3)));
    assert_eq!(background_material(&workspace), MaterialId::from_raw(3));

    workspace.material_ids.insert("fancy".to_owned(), None);
    assert_eq!(background_material(&workspace), basic);
}

#[test]
fn style_shader_parameters_fill_the_material_slots() {
    use ouroboroswm_renderer::{DrawCommand, MaterialId};

    let source = r##"
        function ui()
            wm.type("card", { attributes = {} })
            wm.spawn("card", nil, {
                name = "card",
                rect = { x = 0, y = 0, width = 40, height = 20 },
            })
            wm.style("theme", "card", {
                background = "#112233",
                material = "sea",
                shader_scale = 0.5,
                shader = { speed = 1.0, scale = 3.4, foam = 1.25 },
            })
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    workspace
        .material_ids
        .insert("sea".to_owned(), Some(MaterialId::from_raw(9)));
    workspace.material_params.insert(
        "sea".to_owned(),
        vec![
            "speed".to_owned(),
            "scale".to_owned(),
            "warp".to_owned(),
            "foam".to_owned(),
        ],
    );

    let (params, scale) = scene_of(&workspace, &desktop())
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCommand::ShaderQuad { params, scale, .. } => Some((*params, *scale)),
            _ => None,
        })
        .expect("shader quad");
    assert_eq!(params[..4], [1.0, 3.4, 0.0, 1.25]);
    assert_eq!(params[4..], [0.0; 4]);
    assert_eq!(scale, 0.5, "shader_scale must reach the render command");
}

#[test]
fn wallpaper_config_is_parsed_and_drawn_under_every_object() {
    use crate::layer::DESKTOP_BACKGROUND_Z;
    use ouroboroswm_renderer::TextureId;

    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config
        .load(include_str!("../../../../assets/default.lua"))
        .unwrap();
    let plain = DesktopConfig::from_runtime(config.current()).unwrap();
    assert_eq!(plain.wallpaper.as_deref(), Some("wallpaper"));

    let source = format!(
        "{}\nconfig.desktop.wallpaper = \"wallpaper\"",
        include_str!("../../../../assets/default.lua")
    );
    let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
    config.load(&source).unwrap();
    let mut desktop = DesktopConfig::from_runtime(config.current()).unwrap();
    assert_eq!(desktop.wallpaper.as_deref(), Some("wallpaper"));

    let wallpaper_source = r##"
        function ui()
            wm.image("wallpaper", "builtin:wallpaper")
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop, wallpaper_source).unwrap();
    workspace
        .image_ids
        .insert("wallpaper".to_owned(), Some(TextureId::from_raw(2)));
    let scene = scene_of(&workspace, &desktop);
    assert_eq!(
        textures(&scene),
        vec![(
            Rect::new(0.0, 0.0, desktop.width, desktop.height),
            DESKTOP_BACKGROUND_Z + 1
        )]
    );
    // The opaque desktop colour is still the first command.
    assert!(matches!(
        scene.commands()[0],
        ouroboroswm_renderer::DrawCommand::Quad { z, .. } if z == DESKTOP_BACKGROUND_Z
    ));

    // An unknown wallpaper name must not draw anything nor fail the scene.
    desktop.wallpaper = Some("missing".to_owned());
    let source = r##"
        function ui() end
        function layout(ctx) return {} end
    "##;
    let workspace = Workspace::with_layout(&desktop, source).unwrap();
    let scene = scene_of(&workspace, &desktop);
    assert!(textures(&scene).is_empty());
}

#[test]
fn background_gradient_draws_indexed_vertices_in_the_object_rect() {
    use ouroboroswm_renderer::{DrawCommand, MaterialId, Vertex};

    let source = r##"
        function ui()
            wm.type("card", { attributes = {} })
            wm.spawn("card", nil, {
                name = "card",
                rect = { x = 10, y = 20, width = 200, height = 100 },
            })
            wm.style("user", "card", {
                background = "#000000",
                background_gradient = { "#1e1e2e", "#11111b" },
            })
        end
        function layout(ctx) return {} end
    "##;
    let workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let scene = scene_of(&workspace, &desktop());
    let gradient = scene
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCommand::Custom {
                vertices, indices, ..
            } if vertices.len() == 4 && indices.len() == 6 => Some(vertices.clone()),
            _ => None,
        })
        .expect("gradient custom command");

    let expected: Vec<Vertex> = vec![
        Vertex {
            position: [10.0, 20.0],
            uv: [0.0, 0.0],
            color: [30.0 / 255.0, 30.0 / 255.0, 46.0 / 255.0, 1.0],
        },
        Vertex {
            position: [210.0, 20.0],
            uv: [1.0, 0.0],
            color: [30.0 / 255.0, 30.0 / 255.0, 46.0 / 255.0, 1.0],
        },
        Vertex {
            position: [210.0, 120.0],
            uv: [1.0, 1.0],
            color: [17.0 / 255.0, 17.0 / 255.0, 27.0 / 255.0, 1.0],
        },
        Vertex {
            position: [10.0, 120.0],
            uv: [0.0, 1.0],
            color: [17.0 / 255.0, 17.0 / 255.0, 27.0 / 255.0, 1.0],
        },
    ];
    assert_eq!(gradient, expected);

    // The gradient uses the shared basic material: no extra shader.
    assert!(scene.commands().iter().any(|command| matches!(
        command,
        DrawCommand::Custom { material, .. } if *material == MaterialId::from_raw(0)
    )));
}

#[test]
fn background_gradient_accepts_a_from_to_map_and_rejects_bad_shapes() {
    use ouroboroswm_renderer::DrawCommand;

    let source = r##"
        function ui()
            wm.type("card", { attributes = {} })
            wm.spawn("card", nil, {
                name = "card",
                rect = { x = 0, y = 0, width = 40, height = 20 },
            })
            wm.style("user", "card", {
                background_gradient = { from = "#ff0000", to = "#0000ff" },
            })
        end
        function layout(ctx) return {} end
    "##;
    let workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let scene = scene_of(&workspace, &desktop());
    assert!(scene.commands().iter().any(|command| matches!(
        command,
        DrawCommand::Custom { vertices, .. } if vertices.len() == 4
    )));

    let bad = r##"
        function ui()
            wm.type("card", { attributes = {} })
            wm.spawn("card", nil, {
                name = "card",
                rect = { x = 0, y = 0, width = 40, height = 20 },
            })
            wm.style("user", "card", {
                background = "#123456",
                background_gradient = { "#not-a-colour", "#11111b" },
            })
        end
        function layout(ctx) return {} end
    "##;
    let workspace = Workspace::with_layout(&desktop(), bad).unwrap();
    let scene = scene_of(&workspace, &desktop());
    assert!(
        !scene
            .commands()
            .iter()
            .any(|command| matches!(command, DrawCommand::Custom { .. }))
    );
    // The flat background is still drawn as a fallback.
    assert!(scene.commands().iter().any(|command| matches!(
        command,
        DrawCommand::Quad { rect, .. } if *rect == Rect::new(0.0, 0.0, 40.0, 20.0)
    )));
}

#[test]
fn shadow_is_a_plain_offset_quad_behind_the_object() {
    use ouroboroswm_renderer::DrawCommand;

    let source = r##"
        function ui()
            wm.type("card", { attributes = {} })
            wm.spawn("card", nil, {
                name = "card",
                rect = { x = 10, y = 20, width = 100, height = 50 },
            })
            wm.style("user", "card", {
                background = "#313244",
                shadow = "#00000080",
                shadow_offset = { 6, 9 },
            })
        end
        function layout(ctx) return {} end
    "##;
    let workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let scene = scene_of(&workspace, &desktop());
    let shadow = scene
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCommand::Quad { rect, color, z, .. }
                if *rect == Rect::new(16.0, 29.0, 100.0, 50.0) =>
            {
                Some((*color, *z))
            }
            _ => None,
        })
        .expect("shadow quad");
    assert_eq!(shadow.0.a, 128.0 / 255.0);
    // Object z defaults to 0, so the base is 10 and the shadow sits at 9.
    assert_eq!(shadow.1, 9);
}

#[test]
fn opacity_scales_background_and_border_alpha() {
    use ouroboroswm_renderer::DrawCommand;

    let source = r##"
        function ui()
            wm.type("card", { attributes = {} })
            wm.spawn("card", nil, {
                name = "card",
                rect = { x = 0, y = 0, width = 40, height = 20 },
            })
            wm.style("user", "card", {
                background = "#ff0000",
                border_color = "#00ff00",
                border_width = 2,
                opacity = 0.5,
            })
        end
        function layout(ctx) return {} end
    "##;
    let workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let scene = scene_of(&workspace, &desktop());

    let background = scene
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCommand::Quad {
                rect, color, z: 10, ..
            } if *rect == Rect::new(0.0, 0.0, 40.0, 20.0) => Some(*color),
            _ => None,
        })
        .expect("background quad");
    assert_eq!(
        background,
        ouroboroswm_renderer::Color::new(1.0, 0.0, 0.0, 0.5)
    );

    let border = scene
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCommand::Quad { rect, color, .. } if *rect == Rect::new(0.0, 0.0, 40.0, 2.0) => {
                Some(*color)
            }
            _ => None,
        })
        .expect("border quad");
    assert_eq!(border, ouroboroswm_renderer::Color::new(0.0, 1.0, 0.0, 0.5));
}

#[test]
fn draw_image_commands_resolve_and_skip_unknown_names() {
    use ouroboroswm_renderer::TextureId;

    let source = r##"
        function ui()
            wm.image("icon-terminal", "builtin:icon-terminal")
            wm.type("card", {
                draw = function(self)
                    return {
                        { image = "icon-terminal", x = 2, y = 3, width = 16, height = 16, z = 0 },
                        { image = "missing", x = 30, y = 3, width = 16, height = 16, z = 0 },
                    }
                end,
            })
            wm.spawn("card", nil, {
                name = "card",
                rect = { x = 10, y = 20, width = 100, height = 100 },
            })
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    assert!(workspace.has_image("icon-terminal"));
    workspace
        .image_ids
        .insert("icon-terminal".to_owned(), Some(TextureId::from_raw(7)));

    let scene = scene_of(&workspace, &desktop());
    assert_eq!(
        textures(&scene),
        vec![(Rect::new(12.0, 23.0, 16.0, 16.0), 10)]
    );
}

#[test]
fn ensure_images_upload_once_and_reupload_after_reset() {
    use ouroboroswm_renderer::{DEFAULT_FORMAT, SceneRenderer, TextureId, VulkanContext};

    if VulkanContext::new().is_err() {
        eprintln!("skipping ensure_images test: no Vulkan device");
        return;
    }
    let source = r##"
        function ui()
            wm.image("wallpaper", "builtin:wallpaper")
        end
        function layout(ctx) return {} end
    "##;
    let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
    let context = VulkanContext::new().unwrap();
    let mut renderer = SceneRenderer::new(&context, DEFAULT_FORMAT).unwrap();

    workspace.ensure_images(&mut renderer).unwrap();
    let first = workspace.image_texture("wallpaper");
    assert!(first.is_some());
    workspace.ensure_images(&mut renderer).unwrap();
    assert_eq!(workspace.image_texture("wallpaper"), first);
    assert_eq!(first, Some(TextureId::from_raw(1)));

    workspace.reset_images();
    assert_eq!(workspace.image_texture("wallpaper"), None);
    workspace.ensure_images(&mut renderer).unwrap();
    assert!(workspace.image_texture("wallpaper").is_some());
}

#[test]
fn reset_materials_drops_renderer_local_ids() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    workspace.material_ids.insert(
        "fancy".to_owned(),
        Some(ouroboroswm_renderer::MaterialId::from_raw(7)),
    );
    workspace.reset_materials();
    assert!(workspace.material_ids.is_empty());
}

#[test]
fn window_content_rect_respects_content_inset() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(100.0, 100.0, 800.0, 600.0),
        )
        .unwrap();
    workspace.refresh_styles().unwrap();
    assert_eq!(
        workspace.content_rect(window),
        Some(Rect::new(102.0, 130.0, 796.0, 568.0))
    );
}

#[test]
fn declaration_keys_resolve_to_the_objects_they_created() {
    let workspace = super::Workspace::new(&desktop()).unwrap();
    let (key, object) = workspace
        .declarations
        .iter()
        .next()
        .map(|(key, object)| (key.clone(), *object))
        .unwrap();
    assert_eq!(
        workspace.resolve_target(&ActionTarget::Key(key)),
        Some(object)
    );
    assert_eq!(
        workspace.resolve_target(&ActionTarget::Object(ObjectId::from_raw(999_999))),
        None
    );
}

#[test]
fn invalid_geometry_is_rejected_before_the_tree_changes() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let before = workspace.tree.object(workspace.panel).unwrap().rect();
    assert!(
        workspace
            .apply_geometry_proposal(workspace.panel, Rect::new(0.0, 0.0, -10.0, 30.0))
            .is_err()
    );
    assert_eq!(
        workspace.tree.object(workspace.panel).unwrap().rect(),
        before
    );
}

#[test]
fn a_shadowed_toplevel_renders_its_child_content_and_crops_the_shadow() {
    use ouroboroswm_renderer::{
        Color, DEFAULT_FORMAT, DrawCommand, MaterialId, OffscreenTarget, SceneRenderer, TextureId,
        VulkanContext,
    };

    if VulkanContext::new().is_err() {
        eprintln!("skipping shadow/child render test: no Vulkan device");
        return;
    }
    let context = VulkanContext::new().unwrap();
    let mut renderer = SceneRenderer::new(&context, DEFAULT_FORMAT).unwrap();
    let target = OffscreenTarget::new(&context, 240, 240, DEFAULT_FORMAT).unwrap();

    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(8.0, 8.0, 200.0, 200.0),
        )
        .unwrap();
    workspace.refresh_styles().unwrap();

    // 80x80 shadow buffer: the (20,20)-(60,60) window geometry is blue, the
    // margin that must be cropped away is red.
    let mut shadow = Vec::new();
    for y in 0..80 {
        for x in 0..80 {
            let center = (20..60).contains(&x) && (20..60).contains(&y);
            if center {
                shadow.extend_from_slice(&[0, 0, 255, 255]);
            } else {
                shadow.extend_from_slice(&[255, 0, 0, 255]);
            }
        }
    }
    let shadow = renderer
        .textures_mut()
        .upload(80, 80, ash::vk::Format::R8G8B8A8_UNORM, &shadow)
        .unwrap();
    // 20x20 child buffer in solid green, placed at the geometry origin.
    let child = renderer
        .textures_mut()
        .upload(
            20,
            20,
            ash::vk::Format::R8G8B8A8_UNORM,
            &[0, 255, 0, 255].repeat(400),
        )
        .unwrap();
    assert_ne!(shadow, TextureId::from_raw(0));
    assert_ne!(child, shadow);

    let draw = WindowDraw {
        object: window,
        texture: Some(shadow),
        buffer_size: Some((80, 80)),
        geometry: Some(Rect::new(20.0, 20.0, 40.0, 40.0)),
        scale: 1.0,
        children: vec![super::ChildDraw {
            texture: child,
            buffer_size: (20, 20),
            offset: (20.0, 20.0),
        }],
    };
    let scene = workspace
        .scene(&desktop(), &[draw], MaterialId::from_raw(0))
        .unwrap();
    let rendered = renderer.render(&target, &scene, Color::BLACK).unwrap();

    // The child is drawn after the parent at the same z.
    assert!(scene.commands().iter().any(|command| matches!(
        command,
        DrawCommand::Texture { texture, .. } if *texture == child
    )));
    // The child covers the top-left 100x100 of the 200x200 window (20 logical
    // px at the 40-px geometry scale, scaled 5x). Sample below the 30 px title
    // bar, which is drawn on top by Lua.
    assert_eq!(rendered.pixel_rgba(58, 58), Some([0, 255, 0, 255]));
    // The rest of the window shows the cropped blue center of the shadow
    // buffer, and the red margin must never appear.
    assert_eq!(rendered.pixel_rgba(158, 158), Some([0, 0, 255, 255]));
    let mut red = 0;
    for y in 40..208 {
        for x in 8..208 {
            let [r, _, b, _] = rendered.pixel_rgba(x, y).unwrap();
            if r > 200 && b < 32 {
                red += 1;
            }
        }
    }
    assert_eq!(red, 0, "the CSD shadow margin was not cropped");
}

fn swipe(phase: GesturePhase, fingers: u32, dx: f64, dy: f64) -> GestureInput {
    GestureInput {
        kind: GestureKind::Swipe,
        phase,
        fingers,
        dx,
        dy,
        scale: 1.0,
        rotation: 0.0,
        cancelled: false,
    }
}

#[test]
fn three_finger_swipe_switches_workspace() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    assert!(workspace.tree.object(window).unwrap().visible());

    let begin = workspace
        .dispatch_gesture(swipe(GesturePhase::Begin, 3, 0.0, 0.0), 0.0, 0.0)
        .unwrap();
    assert!(begin.consumed);
    let update = workspace
        .dispatch_gesture(swipe(GesturePhase::Update, 3, -200.0, 8.0), 0.0, 0.0)
        .unwrap();
    assert!(update.consumed);
    let end = workspace
        .dispatch_gesture(swipe(GesturePhase::End, 3, 0.0, 0.0), 0.0, 0.0)
        .unwrap();
    assert!(end.consumed);
    assert!(
        !workspace.tree.object(window).unwrap().visible(),
        "swipe left must leave workspace 1"
    );

    workspace
        .dispatch_gesture(swipe(GesturePhase::Begin, 3, 0.0, 0.0), 0.0, 0.0)
        .unwrap();
    workspace
        .dispatch_gesture(swipe(GesturePhase::Update, 3, 200.0, 0.0), 0.0, 0.0)
        .unwrap();
    workspace
        .dispatch_gesture(swipe(GesturePhase::End, 3, 0.0, 0.0), 0.0, 0.0)
        .unwrap();
    assert!(
        workspace.tree.object(window).unwrap().visible(),
        "swipe right must return to workspace 1"
    );
}

#[test]
fn vertical_three_finger_swipe_maximizes_and_minimizes() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);
    assert!(!workspace.window_maximized(window));

    workspace
        .dispatch_gesture(swipe(GesturePhase::Begin, 3, 0.0, 0.0), 0.0, 0.0)
        .unwrap();
    workspace
        .dispatch_gesture(swipe(GesturePhase::Update, 3, 4.0, -300.0), 0.0, 0.0)
        .unwrap();
    let end = workspace
        .dispatch_gesture(swipe(GesturePhase::End, 3, 0.0, 0.0), 0.0, 0.0)
        .unwrap();
    assert!(end.consumed);
    assert!(
        workspace.window_maximized(window),
        "swipe up must maximize the focused window"
    );
    assert_eq!(workspace.tree.object(window).unwrap().rect().width, 1920.0);

    workspace
        .dispatch_gesture(swipe(GesturePhase::Begin, 3, 0.0, 0.0), 0.0, 0.0)
        .unwrap();
    workspace
        .dispatch_gesture(swipe(GesturePhase::Update, 3, 0.0, 300.0), 0.0, 0.0)
        .unwrap();
    workspace
        .dispatch_gesture(swipe(GesturePhase::End, 3, 0.0, 0.0), 0.0, 0.0)
        .unwrap();
    settle_animations(&mut workspace);
    assert!(!workspace.tree.object(window).unwrap().visible());
    assert_eq!(
        workspace
            .shell
            .inspector()
            .get_computed(window, "minimized")
            .unwrap(),
        json!(true),
        "swipe down must minimize the focused window"
    );
}

#[test]
fn two_finger_pinch_is_not_claimed_by_the_workspace() {
    let mut workspace = super::Workspace::new(&desktop()).unwrap();
    let window = opened_window(&mut workspace);

    for (phase, scale) in [
        (GesturePhase::Begin, 1.0),
        (GesturePhase::Update, 1.5),
        (GesturePhase::End, 1.5),
    ] {
        let outcome = workspace
            .dispatch_gesture(
                GestureInput {
                    kind: GestureKind::Pinch,
                    phase,
                    fingers: 2,
                    dx: if phase == GesturePhase::Update && scale > 1.0 {
                        10.0
                    } else {
                        0.0
                    },
                    dy: 0.0,
                    scale,
                    rotation: 0.0,
                    cancelled: false,
                },
                0.0,
                0.0,
            )
            .unwrap();
        assert!(
            !outcome.consumed,
            "pinch {phase:?} must stay with the focused client"
        );
    }
    assert!(workspace.tree.object(window).unwrap().visible());
    assert_eq!(workspace.tree.focused(), Some(window));
}

#[test]
fn presentation_offsets_scene_without_touching_tree_geometry() {
    use ouroboroswm_renderer::{DrawCommand, MaterialId};

    let desktop = desktop();
    let mut workspace = super::Workspace::new(&desktop).unwrap();
    let panel = workspace.panel;
    let before = workspace.tree.object(panel).unwrap().rect();
    let base = workspace
        .scene(&desktop, &[], MaterialId::from_raw(0))
        .unwrap();
    let (index, base_rect) = base
        .commands()
        .iter()
        .enumerate()
        .find_map(|(index, command)| match command {
            DrawCommand::Quad { rect, .. }
                if rect.width == before.width && rect.height == before.height =>
            {
                Some((index, *rect))
            }
            _ => None,
        })
        .expect("panel quad is drawn");

    workspace.presentations.insert(
        panel,
        Presentation {
            opacity: 0.5,
            x: 10.0,
            y: 5.0,
            rect: None,
        },
    );

    let scene = workspace
        .scene(&desktop, &[], MaterialId::from_raw(0))
        .unwrap();
    let DrawCommand::Quad { rect, color, .. } = &scene.commands()[index] else {
        panic!("panel quad stays a quad");
    };
    assert_eq!(
        *rect,
        Rect::new(
            base_rect.x + 10.0,
            base_rect.y + 5.0,
            base_rect.width,
            base_rect.height
        )
    );
    assert!((color.a - 0.5).abs() < 0.01, "alpha was {}", color.a);
    assert_eq!(workspace.tree.object(panel).unwrap().rect(), before);
    assert!(workspace.resized_windows.is_empty());
}

#[test]
fn presentation_rect_scales_the_scene_without_touching_tree_geometry() {
    use ouroboroswm_renderer::{DrawCommand, MaterialId};

    let desktop = desktop();
    let mut workspace = super::Workspace::new(&desktop).unwrap();
    let panel = workspace.panel;
    let before = workspace.tree.object(panel).unwrap().rect();
    let visual = Rect::new(12.0, 20.0, before.width * 2.0, before.height * 2.0);
    workspace.presentations.insert(
        panel,
        Presentation {
            opacity: 1.0,
            x: 0.0,
            y: 0.0,
            rect: Some(visual),
        },
    );

    let scene = workspace
        .scene(&desktop, &[], MaterialId::from_raw(0))
        .unwrap();
    assert!(
        scene.commands().iter().any(|command| matches!(
            command,
            DrawCommand::Quad { rect, .. }
                if (rect.width - visual.width).abs() < 0.01
                    && (rect.height - visual.height).abs() < 0.01
        )),
        "presentation rect is used for panel draw commands"
    );
    assert_eq!(workspace.tree.object(panel).unwrap().rect(), before);
    assert!(workspace.resized_windows.is_empty());
}
