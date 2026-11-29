use serde_json::json;

use ouroboroswm_core::{ObjectTree, Rect};
use ouroboroswm_inspect::{Inspector, ObjectType};
use ouroboroswm_shell::{LAYER_TYPE, PANEL_TYPE, Shell, WINDOW_TYPE};

#[test]
fn registers_every_builtin_type() {
    let shell = Shell::new().unwrap();
    let registry = shell.inspector().registry();
    assert_eq!(registry.len(), 9);
    for name in [
        WINDOW_TYPE,
        PANEL_TYPE,
        "button",
        "icon",
        "text",
        "frame",
        "inspector",
        "popup",
        LAYER_TYPE,
    ] {
        assert!(registry.id_by_name(name).is_ok(), "missing type {name}");
    }
}

#[test]
fn spawn_window_creates_tree_node_and_binds_schema() {
    let mut shell = Shell::new().unwrap();
    let mut tree = ObjectTree::new();
    let root = tree
        .create(None, Rect::new(0.0, 0.0, 100.0, 100.0))
        .unwrap();
    let window = shell
        .spawn_window(&mut tree, Some(root), Rect::new(0.0, 0.0, 80.0, 60.0))
        .unwrap();

    assert_eq!(tree.parent(window).unwrap(), Some(root));
    assert_eq!(
        shell.inspector().bound_type(window).unwrap(),
        shell.types().window
    );
    assert_eq!(shell.inspector().get(window, "title").unwrap(), json!(""));
    assert_eq!(
        shell.inspector().get(window, "border_width").unwrap(),
        json!(2.0)
    );
}

#[test]
fn edits_are_stored_as_source_values() {
    let mut shell = Shell::new().unwrap();
    let mut tree = ObjectTree::new();
    let panel = shell
        .spawn_panel(&mut tree, None, Rect::new(0.0, 0.0, 200.0, 32.0))
        .unwrap();

    shell
        .inspector_mut()
        .set(panel, "edge", json!("bottom"))
        .unwrap();
    assert_eq!(
        shell.inspector().source(panel).unwrap().get("edge"),
        Some(&json!("bottom"))
    );
    assert_eq!(
        shell.inspector().get(panel, "edge").unwrap(),
        json!("bottom")
    );
}

#[test]
fn enum_attribute_rejects_unknown_edge() {
    let mut shell = Shell::new().unwrap();
    let mut tree = ObjectTree::new();
    let panel = shell
        .spawn_panel(&mut tree, None, Rect::new(0.0, 0.0, 200.0, 32.0))
        .unwrap();
    assert!(
        shell
            .inspector_mut()
            .set(panel, "edge", json!("middle"))
            .is_err()
    );
}

#[test]
fn failed_binding_removes_the_new_node() {
    let mut foreign = Inspector::new();
    let foreign_type = foreign
        .register_type(ObjectType::new("foreign", vec![]))
        .unwrap();
    assert_eq!(foreign.registry().len(), 1);
    assert!(foreign.registry().id_by_name("foreign").is_ok());

    let mut shell = Shell::new().unwrap();
    let mut tree = ObjectTree::new();
    let result = shell.spawn(&mut tree, foreign_type, None, Rect::new(0.0, 0.0, 1.0, 1.0));
    assert!(result.is_err());
    assert!(tree.is_empty());
}

#[test]
fn spawn_layer_binds_the_layer_schema() {
    let mut shell = Shell::new().unwrap();
    let mut tree = ObjectTree::new();
    let root = tree
        .create(None, Rect::new(0.0, 0.0, 100.0, 100.0))
        .unwrap();
    let layer = shell
        .spawn_layer(&mut tree, Some(root), Rect::new(0.0, 0.0, 100.0, 30.0))
        .unwrap();

    assert_eq!(
        shell.inspector().bound_type(layer).unwrap(),
        shell.types().layer
    );
    assert_eq!(
        shell.inspector().get(layer, "exclusive_zone").unwrap(),
        json!(0)
    );
    assert_eq!(
        shell
            .inspector()
            .get(layer, "keyboard_interactivity")
            .unwrap(),
        json!("none")
    );
}
