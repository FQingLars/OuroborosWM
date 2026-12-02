use super::geometry::{surface_origin, topmost_object};
use super::scale::output_index_for_rect;
use super::{
    ActiveConstraint, ConstraintKind, FocusState, OutputInfo, PointerMotion, Protocol,
    apply_layer_attributes, confine_local, constraint_motion, copy_shm, global_bounds,
    ime_parent_geometry, left_to_right_positions, popup_rect,
};
use crate::settings::{ConfigPaths, Overrides};
use crate::workspace::{DesktopConfig, Workspace};
use ash::vk;
use ouroboroswm_core::Rect;
use smithay::input::SeatHandler;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{RectangleKind, RegionAttributes};
use smithay::wayland::shell::wlr_layer::{
    Anchor, ExclusiveZone, KeyboardInteractivity, Layer, LayerSurfaceCachedState, Margins,
};
use smithay::wayland::shm::BufferData;

fn data(width: i32, height: i32, stride: i32, format: wl_shm::Format) -> BufferData {
    BufferData {
        offset: 0,
        width,
        height,
        stride,
        format,
    }
}

#[test]
fn output_protocols_copy_client_shm_buffers() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };

    let output = Protocol::new_for_output(&desktop, None).unwrap();
    assert!(output.state.copy_shm);
    assert_eq!(output.outputs().len(), 1);
    assert_eq!(output.outputs()[0].rect, Rect::new(0.0, 0.0, 640.0, 480.0));

    let headless = Protocol::new(&desktop, false).unwrap();
    assert!(!headless.state.copy_shm);
}

#[test]
fn cursor_image_tracks_hidden_and_named_status() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut protocol = Protocol::new(&desktop, true).unwrap();
    let seat = protocol.state.seat.clone();

    protocol
        .state
        .cursor_image(&seat, CursorImageStatus::Hidden);
    assert!(matches!(
        protocol.state.cursor_status,
        CursorImageStatus::Hidden
    ));

    protocol
        .state
        .cursor_image(&seat, CursorImageStatus::Named(CursorIcon::Text));
    assert_eq!(
        protocol.state.cursor_status,
        CursorImageStatus::Named(CursorIcon::Text)
    );
    assert!(protocol.state.dirty);
}

fn output(name: &str, position: (i32, i32), width: i32, height: i32) -> OutputInfo {
    OutputInfo {
        name: name.to_owned(),
        make: "OuroborosWM".to_owned(),
        model: name.to_owned(),
        physical_size: (0, 0),
        position,
        width,
        height,
        scale: 1.0,
        refresh: 60_000,
    }
}

#[test]
fn outputs_are_arranged_left_to_right_into_one_bounding_box() {
    let sizes = [(1920, 1080), (2560, 1600), (1280, 720)];
    let positions = left_to_right_positions(&sizes);
    assert_eq!(positions, vec![(0, 0), (1920, 0), (4480, 0)]);

    let rects = [
        Rect::new(0.0, 0.0, 1920.0, 1080.0),
        Rect::new(1920.0, 0.0, 2560.0, 1600.0),
        Rect::new(4480.0, 0.0, 1280.0, 720.0),
    ];
    assert_eq!(global_bounds(&rects), Rect::new(0.0, 0.0, 5760.0, 1600.0));
    assert_eq!(left_to_right_positions(&[]), Vec::<(i32, i32)>::new());
    assert_eq!(global_bounds(&[]), Rect::default());
}

#[test]
fn layer_shell_global_starts_without_surfaces() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };

    let protocol = Protocol::new(&desktop, false).unwrap();
    assert_eq!(protocol.state.layer_shell_state.layer_surfaces().count(), 0);
    assert!(protocol.state.layers.is_empty());
}

#[test]
fn layer_attributes_expose_protocol_state_to_lua() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut workspace = Workspace::new(&desktop).unwrap();
    let object = workspace
        .shell
        .spawn_layer(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(0.0, 0.0, 640.0, 30.0),
        )
        .unwrap();
    let state = LayerSurfaceCachedState {
        size: Size::<i32, Logical>::new(0, 30),
        anchor: Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
        exclusive_zone: ExclusiveZone::Exclusive(30),
        margin: Margins {
            top: 5,
            ..Margins::default()
        },
        keyboard_interactivity: KeyboardInteractivity::Exclusive,
        layer: Layer::Top,
        ..LayerSurfaceCachedState::default()
    };

    assert!(apply_layer_attributes(
        &mut workspace,
        object,
        "bar",
        "eDP-1",
        state
    ));
    let inspector = workspace.shell.inspector();
    for (name, expected) in [
        ("namespace", serde_json::json!("bar")),
        ("layer", serde_json::json!("top")),
        ("anchors", serde_json::json!("top|left|right")),
        ("margin_top", serde_json::json!(5)),
        ("exclusive_zone", serde_json::json!(30)),
        ("exclusive_edge", serde_json::json!("top")),
        ("exclusive_inset", serde_json::json!(35)),
        ("keyboard_interactivity", serde_json::json!("exclusive")),
        ("output", serde_json::json!("eDP-1")),
    ] {
        assert_eq!(
            inspector.get(object, name).unwrap(),
            expected,
            "attribute `{name}`"
        );
    }
    // Re-applying the same state is a no-op.
    assert!(!apply_layer_attributes(
        &mut workspace,
        object,
        "bar",
        "eDP-1",
        state
    ));
}

#[test]
fn multi_output_protocol_registers_every_output_as_a_viewport() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let outputs = [
        output("eDP-1", (0, 0), 800, 600),
        output("DP-1", (800, 0), 1024, 768),
    ];

    let protocol = Protocol::new_multi_output(&desktop, false, &outputs).unwrap();
    assert_eq!(protocol.outputs().len(), 2);
    assert_eq!(protocol.outputs()[0].info.name, "eDP-1");
    assert_eq!(protocol.outputs()[1].info.name, "DP-1");
    assert_eq!(
        protocol.outputs()[1].rect,
        Rect::new(800.0, 0.0, 1024.0, 768.0)
    );
    // The global desktop is the bounding box of the viewports, not the
    // original single-output config size.
    assert_eq!(protocol.desktop.width, 1824.0);
    assert_eq!(protocol.desktop.height, 768.0);
}

#[test]
fn surface_output_uses_the_largest_overlap_then_the_cursor() {
    let outputs = [
        Rect::new(0.0, 0.0, 800.0, 600.0),
        Rect::new(800.0, 0.0, 1024.0, 768.0),
    ];
    // Mostly on the second output despite starting on the first.
    assert_eq!(
        output_index_for_rect(&outputs, Rect::new(760.0, 0.0, 100.0, 100.0), (10.0, 10.0)),
        Some(1)
    );
    // Fully on the first.
    assert_eq!(
        output_index_for_rect(&outputs, Rect::new(100.0, 100.0, 50.0, 50.0), (900.0, 10.0)),
        Some(0)
    );
    // Off-screen frames fall back to the output under the cursor.
    assert_eq!(
        output_index_for_rect(
            &outputs,
            Rect::new(5000.0, 5000.0, 10.0, 10.0),
            (900.0, 10.0)
        ),
        Some(1)
    );
    assert_eq!(
        output_index_for_rect(
            &outputs,
            Rect::new(5000.0, 5000.0, 10.0, 10.0),
            (10.0, 10.0)
        ),
        Some(0)
    );
    assert_eq!(
        output_index_for_rect(&[], Rect::new(0.0, 0.0, 10.0, 10.0), (0.0, 0.0)),
        None
    );
}

#[test]
fn output_rect_is_logical_and_mode_stays_physical() {
    let info = OutputInfo {
        scale: 2.0,
        ..output("eDP-1", (100, 50), 3840, 2160)
    };
    assert_eq!(info.logical_size(), (1920.0, 1080.0));
    assert_eq!(info.rect(), Rect::new(100.0, 50.0, 1920.0, 1080.0));

    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 2.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut protocol =
        Protocol::new_multi_output(&desktop, false, &[info]).expect("protocol with scaled output");
    protocol.resize_output(1000.0, 500.0);
    let entry = &protocol.outputs()[0];
    assert_eq!(entry.info.width, 2000);
    assert_eq!(entry.info.height, 1000);
    assert_eq!(entry.rect, Rect::new(100.0, 50.0, 1000.0, 500.0));
    assert_eq!(protocol.desktop.width, 1000.0);
    assert_eq!(protocol.desktop.height, 500.0);
}

#[test]
fn failed_output_layout_leaves_the_previous_outputs_intact() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let source = r#"
        function ui() end
        function layout(ctx)
            if ctx.width > 1000 then
                error("output too wide")
            end
            return {}
        end
    "#;
    let base = std::env::temp_dir().join(format!(
        "ouroboroswm-output-transaction-{}.lua",
        std::process::id()
    ));
    let paths = ConfigPaths {
        overrides: base.with_extension("json"),
        base,
    };
    let mut protocol = Protocol::new_configured(
        &desktop,
        false,
        Some(output("eDP-1", (0, 0), 640, 480)),
        source.to_owned(),
        &paths,
        Overrides::default(),
    )
    .unwrap();
    let before = protocol.outputs()[0].info.clone();
    let error = protocol
        .replace_outputs(vec![
            output("eDP-1", (0, 0), 1920, 1080),
            output("DP-1", (1920, 0), 1280, 720),
        ])
        .unwrap_err();
    assert!(error.to_string().contains("output too wide"));
    assert_eq!(protocol.outputs().len(), 1);
    assert_eq!(protocol.outputs()[0].info.name, before.name);
    assert_eq!(protocol.outputs()[0].info.width, before.width);
    assert_eq!(protocol.outputs()[0].info.height, before.height);
    assert_eq!(protocol.outputs()[0].info.position, before.position);
    assert_eq!(protocol.desktop.width, 640.0);
    assert_eq!(protocol.desktop.height, 480.0);
}

#[test]
fn replace_outputs_reuses_names_and_recomputes_the_global_desktop() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let outputs = [
        output("eDP-1", (0, 0), 800, 600),
        output("DP-1", (800, 0), 1024, 768),
    ];
    let mut protocol = Protocol::new_multi_output(&desktop, false, &outputs).unwrap();
    let edp = protocol.outputs()[0].output.clone();

    protocol
        .replace_outputs(vec![
            output("eDP-1", (0, 0), 1920, 1080),
            output("HDMI-A-1", (1920, 0), 1280, 720),
        ])
        .unwrap();

    assert_eq!(protocol.outputs().len(), 2);
    assert_eq!(protocol.outputs()[0].info.name, "eDP-1");
    assert_eq!(protocol.outputs()[0].info.width, 1920);
    // The surviving connector keeps its Output (and therefore its wl_output).
    assert_eq!(protocol.outputs()[0].output, edp);
    assert_eq!(protocol.outputs()[1].info.name, "HDMI-A-1");
    assert_eq!(
        protocol.outputs()[1].rect,
        Rect::new(1920.0, 0.0, 1280.0, 720.0)
    );
    assert_eq!(protocol.desktop.width, 3200.0);
    assert_eq!(protocol.desktop.height, 1080.0);

    // An empty connector list is rejected and leaves the last good set intact.
    assert!(protocol.replace_outputs(Vec::new()).is_err());
    assert_eq!(protocol.outputs().len(), 2);
}

#[test]
fn protocol_is_dirty_until_the_first_frame_and_after_input() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut protocol = Protocol::new(&desktop, false).unwrap();
    assert!(protocol.dirty());
    protocol.clear_dirty();
    assert!(!protocol.dirty());
    protocol.pointer_motion(10.0, 10.0);
    assert!(protocol.dirty());
    protocol.clear_dirty();
    assert!(!protocol.dirty());
}

#[test]
fn forwarded_press_arms_key_repeat_and_release_disarms_it() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut protocol = Protocol::new(&desktop, false).unwrap();
    protocol.key(30, true);
    assert!(protocol.repeat_key.is_some());
    protocol.tick_key_repeat(std::time::Instant::now() + std::time::Duration::from_secs(1));
    assert!(protocol.repeat_key.unwrap().next_at > std::time::Instant::now());
    protocol.key(30, false);
    assert!(protocol.repeat_key.is_none());
}

#[test]
fn pointer_click_on_lua_menu_toggles_the_launcher() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut protocol = Protocol::new(&desktop, false).unwrap();
    let menu = protocol
        .state
        .workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| protocol.state.workspace.object_name(*id) == Some("menu"))
        .expect("default UI has a menu button");
    let launcher = protocol
        .state
        .workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| protocol.state.workspace.object_name(*id) == Some("launcher"))
        .expect("default UI has a launcher object");
    assert!(
        !protocol
            .state
            .workspace
            .tree
            .object(launcher)
            .unwrap()
            .visible()
    );
    let rect = protocol.state.workspace.tree.object(menu).unwrap().rect();
    let x = f64::from(rect.x + rect.width / 2.0);
    let y = f64::from(rect.y + rect.height / 2.0);

    protocol.pointer_motion(x, y);
    protocol.pointer_button(0x110, true);
    protocol.pointer_button(0x110, false);

    assert!(
        protocol
            .state
            .workspace
            .tree
            .object(launcher)
            .unwrap()
            .visible()
    );
}

#[test]
fn pointer_motion_leaves_the_previous_lua_object() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut protocol = Protocol::new(&desktop, false).unwrap();
    let menu = protocol
        .state
        .workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| protocol.state.workspace.object_name(*id) == Some("menu"))
        .expect("default UI has a menu button");
    let rect = protocol.state.workspace.tree.object(menu).unwrap().rect();
    let x = f64::from(rect.x + rect.width / 2.0);
    let y = f64::from(rect.y + rect.height / 2.0);

    protocol.pointer_motion(x, y);
    assert_eq!(protocol.lua_hover, Some(menu));

    let empty = protocol
        .state
        .workspace
        .object_at(320.0, 240.0)
        .expect("the desktop object covers empty space");
    assert_ne!(empty, menu);
    protocol.pointer_motion(320.0, 240.0);
    assert_eq!(protocol.lua_hover, Some(empty));
}

#[test]
fn touch_tap_on_lua_menu_toggles_the_launcher() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut protocol = Protocol::new(&desktop, false).unwrap();
    let menu = protocol
        .state
        .workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| protocol.state.workspace.object_name(*id) == Some("menu"))
        .expect("default UI has a menu button");
    let launcher = protocol
        .state
        .workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| protocol.state.workspace.object_name(*id) == Some("launcher"))
        .expect("default UI has a launcher object");
    let rect = protocol.state.workspace.tree.object(menu).unwrap().rect();
    let x = f64::from(rect.x + rect.width / 2.0);
    let y = f64::from(rect.y + rect.height / 2.0);

    protocol.touch_down(0, x, y);
    protocol.touch_up(0);
    assert!(
        protocol
            .state
            .workspace
            .tree
            .object(launcher)
            .unwrap()
            .visible()
    );

    protocol.touch_down(0, x, y);
    protocol.touch_up(0);
    let start = std::time::Instant::now();
    for step in 0..60 {
        protocol
            .state
            .workspace
            .tick_frame(start + std::time::Duration::from_millis(step * 20));
    }
    assert!(
        !protocol
            .state
            .workspace
            .tree
            .object(launcher)
            .unwrap()
            .visible()
    );
}

#[test]
fn touch_inside_the_inspector_is_swallowed() {
    let desktop = DesktopConfig {
        name: "test".to_owned(),
        width: 640.0,
        height: 480.0,
        panel_height: 32.0,
        background: "#000000".to_owned(),
        panel_background: "#111111".to_owned(),
        panel_foreground: "#ffffff".to_owned(),
        focus_border: "#89b4fa".to_owned(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let mut protocol = Protocol::new(&desktop, false).unwrap();
    assert!(
        protocol
            .state
            .workspace
            .handle_inspector_key(88, false)
            .unwrap()
    );
    let inspector = protocol
        .state
        .workspace
        .tree
        .preorder()
        .into_iter()
        .find(|id| protocol.state.workspace.object_name(*id) == Some("inspector"))
        .expect("default UI has an inspector");
    let rect = protocol
        .state
        .workspace
        .tree
        .object(inspector)
        .unwrap()
        .rect();
    let x = f64::from(rect.x + rect.width / 2.0);
    let y = f64::from(rect.y + rect.height / 2.0);

    protocol.touch_down(0, x, y);
    assert_eq!(protocol.touch_lua.len(), 1);
    assert!(protocol.touch_lua.get(&0).unwrap().inspector);
    protocol.touch_motion(0, x + 8.0, y + 8.0);
    protocol.touch_up(0);
    assert!(protocol.touch_lua.is_empty());
    assert!(protocol.state.workspace.inspector_visible());
}

#[test]
fn copies_argb_rows_with_padding() {
    // 2x2, stride 12 (4 bytes of padding per row), BGRA bytes.
    let mut buffer = Vec::new();
    for row in 0..2 {
        buffer.extend_from_slice(&[0, 0, 255, 255]); // red
        buffer.extend_from_slice(&[0, 255, 0, 255]); // green
        buffer.extend_from_slice(&[0xAA; 4]); // padding
        assert_eq!(buffer.len(), (row + 1) * 12);
    }
    let copied = copy_shm(
        buffer.as_ptr(),
        buffer.len(),
        data(2, 2, 12, wl_shm::Format::Argb8888),
    )
    .unwrap();
    assert_eq!(copied.width, 2);
    assert_eq!(copied.height, 2);
    assert_eq!(copied.format, vk::Format::B8G8R8A8_UNORM);
    assert_eq!(
        copied.pixels,
        vec![
            0, 0, 255, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 255, 0, 255
        ]
    );
}

#[test]
fn forces_xrgb_alpha_to_opaque() {
    let buffer = [0, 0, 255, 0];
    let copied = copy_shm(
        buffer.as_ptr(),
        buffer.len(),
        data(1, 1, 4, wl_shm::Format::Xrgb8888),
    )
    .unwrap();
    assert_eq!(copied.pixels, vec![0, 0, 255, 255]);
}

#[test]
fn rejects_empty_short_and_unsupported_buffers() {
    let buffer = [0u8; 4];
    assert!(
        copy_shm(
            buffer.as_ptr(),
            buffer.len(),
            data(0, 1, 4, wl_shm::Format::Argb8888)
        )
        .is_err()
    );
    assert!(
        copy_shm(
            buffer.as_ptr(),
            buffer.len(),
            data(2, 1, 8, wl_shm::Format::Argb8888)
        )
        .is_err()
    );
    assert!(
        copy_shm(
            buffer.as_ptr(),
            buffer.len(),
            data(1, 2, 4, wl_shm::Format::Argb8888)
        )
        .is_err()
    );
    assert!(
        copy_shm(
            buffer.as_ptr(),
            buffer.len(),
            data(1, 1, 4, wl_shm::Format::Rgb888)
        )
        .is_err()
    );
}

#[test]
fn render_capture_places_the_shm_texture_inside_the_window() {
    use ouroboroswm_core::Rect;
    use ouroboroswm_renderer::VulkanContext;

    if VulkanContext::new().is_err() {
        eprintln!("skipping render_capture test: no Vulkan device");
        return;
    }

    let desktop = crate::workspace::DesktopConfig {
        name: "test".into(),
        width: 32.0,
        height: 32.0,
        panel_height: 2.0,
        background: "#111111".into(),
        panel_background: "#222222".into(),
        panel_foreground: "#ffffff".into(),
        focus_border: "#89b4fa".into(),
        focus_width: 2.0,
        scale: 1.0,
        output_scales: std::collections::BTreeMap::new(),
        wallpaper: None,
    };
    let source = r#"
        function layout(ctx)
            local result = {}
            for _, object in ipairs(ctx.objects) do
                if object.type == "root" then
                    result[#result + 1] = {
                        id = object.id, x = 0, y = 0,
                        width = ctx.width, height = ctx.height,
                    }
                elseif object.type == "panel" then
                    result[#result + 1] = {
                        id = object.id, x = 0, y = 0,
                        width = ctx.width, height = 2,
                    }
                end
            end
            return result
        end
    "#;
    let mut workspace = super::Workspace::with_layout(&desktop, source).unwrap();
    let window = workspace
        .shell
        .spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(8.0, 8.0, 8.0, 8.0),
        )
        .unwrap();
    workspace
        .shell
        .inspector_mut()
        .set(window, "title_height", serde_json::json!(0.0))
        .unwrap();
    workspace.refresh_styles().unwrap();
    let frame = super::PendingFrame::Shm(super::ShmFrame {
        object: window,
        surface: None,
        width: 2,
        height: 2,
        format: vk::Format::B8G8R8A8_UNORM,
        pixels: [0, 0, 255, 255].repeat(4),
    });
    let rendered = super::render_capture(&desktop, &mut workspace, frame).unwrap();
    assert_eq!(rendered.pixel_rgba(10, 10), Some([255, 0, 0, 255]));
    assert_eq!(rendered.pixel_rgba(0, 5), Some([0x11, 0x11, 0x11, 255]));
}

#[test]
fn hit_test_prefers_the_topmost_window() {
    use ouroboroswm_core::Rect;

    let windows = [
        (1, Rect::new(0.0, 0.0, 100.0, 100.0), 0),
        (2, Rect::new(50.0, 50.0, 100.0, 100.0), 0),
    ];
    assert_eq!(topmost_object(windows.into_iter(), 75.0, 75.0), Some(2));
    assert_eq!(topmost_object(windows.into_iter(), 10.0, 10.0), Some(1));
    assert_eq!(topmost_object(windows.into_iter(), 500.0, 500.0), None);
    assert_eq!(topmost_object(windows.into_iter(), 200.0, 200.0), None);

    let raised = [
        (1, Rect::new(0.0, 0.0, 100.0, 100.0), 5),
        (2, Rect::new(0.0, 0.0, 100.0, 100.0), 0),
    ];
    assert_eq!(topmost_object(raised.into_iter(), 25.0, 25.0), Some(1));
}

#[test]
fn touch_focus_origin_is_the_surface_top_left() {
    let point = Point::<f64, Logical>::from((120.0, 80.0));
    let local = Point::<f64, Logical>::from((20.0, 30.0));
    assert_eq!(
        surface_origin(point, local),
        Point::<f64, Logical>::from((100.0, 50.0))
    );
}

/// Smithay localizes pointer events exactly like touch events: the focus tuple
/// carries the surface origin and `PointerInternal::motion` subtracts it from
/// the global position (`event.location - loc`). `State::window_at` returns the
/// surface-local point used by constraints, so the pointer path must convert it
/// with `surface_origin` before handing it to `PointerHandle::motion`; dropping
/// that step makes every client receive the window's scene origin as its
/// pointer position.
#[test]
fn pointer_focus_point_is_the_surface_origin() {
    let rect = Rect::new(300.0, 200.0, 800.0, 600.0);
    let pointer = Point::<f64, Logical>::from((450.0, 260.0));
    let local =
        Point::<f64, Logical>::from((pointer.x - f64::from(rect.x), pointer.y - f64::from(rect.y)));
    assert_eq!(
        surface_origin(pointer, local),
        Point::<f64, Logical>::from((300.0, 200.0))
    );
    // The surface-local point itself is not a valid focus tuple: Smithay would
    // subtract it from the global position and hand the client the difference.
    assert_ne!(local, Point::<f64, Logical>::from((300.0, 200.0)));
}

#[test]
fn popup_rect_is_relative_to_the_parent() {
    use ouroboroswm_core::Rect;
    use smithay::utils::{Logical, Point, Rectangle, Size};

    let parent = Rect::new(100.0, 200.0, 800.0, 600.0);
    let geometry = Rectangle::<i32, Logical>::new(Point::from((10, 20)), Size::from((100, 50)));
    assert_eq!(
        popup_rect(parent, &geometry),
        Rect::new(110.0, 220.0, 100.0, 50.0)
    );
}

#[test]
fn text_input_focus_enters_and_leaves_once_per_transition() {
    let mut focus = FocusState::<u32>::default();

    // First focus enters without a leave.
    assert_eq!(focus.transition(Some(1)), (None, Some(1)));
    // Focusing the same surface is not a transition.
    assert_eq!(focus.transition(Some(1)), (None, None));
    // Moving focus leaves the old surface and enters the new one.
    assert_eq!(focus.transition(Some(2)), (Some(1), Some(2)));
    // Losing focus leaves without entering.
    assert_eq!(focus.transition(None), (Some(2), None));
    assert_eq!(focus.transition(None), (None, None));
}

#[test]
fn text_input_focus_only_blurs_the_matching_surface() {
    let mut focus = FocusState::<u32>::default();
    let _ = focus.transition(Some(7));

    // A different surface disappearing must not clear the focus.
    assert!(!focus.blur(&9));
    assert_eq!(focus.transition(Some(7)), (None, None));

    assert!(focus.blur(&7));
    assert!(!focus.blur(&7));
    assert_eq!(focus.transition(Some(7)), (None, Some(7)));
}

#[test]
fn ime_parent_geometry_rounds_mapped_surfaces_and_defaults_when_missing() {
    let mapped =
        Rectangle::<f64, Logical>::new(Point::from((12.4, 20.6)), Size::from((300.7, 200.2)));
    assert_eq!(
        ime_parent_geometry(Some(mapped)),
        Rectangle::<i32, Logical>::new(Point::from((12, 21)), Size::from((301, 200)))
    );
    assert_eq!(
        ime_parent_geometry(None),
        Rectangle::<i32, Logical>::default()
    );
}

fn region(rects: &[(RectangleKind, i32, i32, i32, i32)]) -> RegionAttributes {
    RegionAttributes {
        rects: rects
            .iter()
            .map(|(kind, x, y, width, height)| {
                (
                    *kind,
                    Rectangle::<i32, Logical>::new(
                        Point::from((*x, *y)),
                        Size::from((*width, *height)),
                    ),
                )
            })
            .collect(),
    }
}

#[test]
fn locked_pointer_freezes_at_the_first_surface_local_position() {
    let constraint = ActiveConstraint {
        kind: ConstraintKind::Locked,
        region: None,
    };
    let requested = Point::<f64, Logical>::new(140.0, 120.0);

    // First motion freezes the surface-local part of the requested point
    // and suppresses the event.
    let (motion, frozen) = constraint_motion(
        false,
        requested,
        Point::from((100.0, 100.0)),
        Size::from((200.0, 200.0)),
        Some(&constraint),
        None,
    );
    assert_eq!(motion, PointerMotion::Frozen);
    assert_eq!(frozen, Some(Point::from((40.0, 20.0))));

    // Later motions keep the frozen point even far outside the surface.
    let (motion, frozen) = constraint_motion(
        false,
        Point::from((900.0, 900.0)),
        Point::from((100.0, 100.0)),
        Size::from((200.0, 200.0)),
        Some(&constraint),
        frozen,
    );
    assert_eq!(motion, PointerMotion::Frozen);
    assert_eq!(frozen, Some(Point::from((40.0, 20.0))));
}

#[test]
fn confined_pointer_clamps_to_the_surface_without_a_region() {
    let size = Size::<f64, Logical>::from((100.0, 100.0));
    assert_eq!(
        confine_local(Point::from((-10.0, 150.0)), size, None),
        Point::from((0.0, 100.0))
    );
    assert_eq!(
        confine_local(Point::from((40.0, 60.0)), size, None),
        Point::from((40.0, 60.0))
    );
}

#[test]
fn confined_pointer_clamps_to_region_edges() {
    let size = Size::<f64, Logical>::from((100.0, 100.0));
    let region = region(&[(RectangleKind::Add, 10, 10, 20, 20)]);

    assert_eq!(
        confine_local(Point::from((0.0, 0.0)), size, Some(&region)),
        Point::from((10.0, 10.0))
    );
    assert_eq!(
        confine_local(Point::from((50.0, 50.0)), size, Some(&region)),
        Point::from((30.0, 30.0))
    );
    // Closed edges are inside the region.
    assert_eq!(
        confine_local(Point::from((30.0, 30.0)), size, Some(&region)),
        Point::from((30.0, 30.0))
    );
}

#[test]
fn zero_sized_surfaces_and_regions_are_safe() {
    assert_eq!(
        confine_local(Point::from((50.0, 50.0)), Size::from((0.0, 0.0)), None),
        Point::from((0.0, 0.0))
    );

    let region = region(&[(RectangleKind::Add, 20, 30, 0, 0)]);
    assert_eq!(
        confine_local(
            Point::from((50.0, 50.0)),
            Size::from((100.0, 100.0)),
            Some(&region)
        ),
        Point::from((20.0, 30.0))
    );
}

#[test]
fn popup_grab_takes_precedence_over_pointer_constraints() {
    let constraint = ActiveConstraint {
        kind: ConstraintKind::Locked,
        region: None,
    };
    let frozen = Point::<f64, Logical>::from((12.0, 24.0));
    let requested = Point::<f64, Logical>::from((80.0, 90.0));

    // An active grab passes the requested location through untouched.
    let (motion, frozen_after) = constraint_motion(
        true,
        requested,
        Point::from((100.0, 100.0)),
        Size::from((50.0, 50.0)),
        Some(&constraint),
        Some(frozen),
    );
    assert_eq!(motion, PointerMotion::Send(requested));
    assert_eq!(frozen_after, Some(frozen));

    // Without the grab the lock freezes the pointer.
    let (motion, frozen_after) = constraint_motion(
        false,
        requested,
        Point::from((100.0, 100.0)),
        Size::from((50.0, 50.0)),
        Some(&constraint),
        Some(frozen),
    );
    assert_eq!(motion, PointerMotion::Frozen);
    assert_eq!(frozen_after, Some(frozen));
}
