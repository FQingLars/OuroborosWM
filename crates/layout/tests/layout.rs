use std::collections::BTreeMap;

use ouroboroswm_core::{ObjectId, ObjectTree, Rect};
use ouroboroswm_inspect::{AttributeDef, AttributeKind, Inspector, ObjectType};
use ouroboroswm_layout::{
    LayoutAssignment, LayoutEngine, LayoutError, LayoutObject, LayoutScene, apply_assignments,
};
use serde_json::json;

fn view(id: u64, parent: Option<u64>, type_name: &str, rect: Rect) -> LayoutObject {
    LayoutObject {
        id: ObjectId::from_raw(id),
        parent: parent.map(ObjectId::from_raw),
        type_name: type_name.to_owned(),
        rect,
        z: 0,
        visible: true,
        children: Vec::new(),
        attributes: BTreeMap::new(),
    }
}

fn scene(width: f32, height: f32, objects: Vec<LayoutObject>) -> LayoutScene {
    LayoutScene {
        width,
        height,
        objects,
    }
}

#[test]
fn lays_out_root_and_panel_from_attributes() {
    let engine = LayoutEngine::new(
        r#"
        function layout(ctx)
            local rects = {}
            for _, object in ipairs(ctx.objects) do
                if object.type == "root" then
                    rects[#rects + 1] = {
                        id = object.id,
                        x = 0,
                        y = 0,
                        width = ctx.width,
                        height = ctx.height,
                    }
                elseif object.type == "panel" then
                    rects[#rects + 1] = {
                        id = object.id,
                        x = 0,
                        y = 0,
                        width = ctx.width,
                        height = object.attributes.thickness,
                    }
                end
            end
            return rects
        end
        "#,
    )
    .unwrap();

    let mut root = view(0, None, "root", Rect::new(0.0, 0.0, 10.0, 10.0));
    let mut panel = view(1, Some(0), "panel", Rect::new(0.0, 0.0, 10.0, 10.0));
    panel.attributes.insert("thickness".to_owned(), json!(40.0));
    root.children = vec![panel.id];

    let assignments = engine
        .layout(&scene(800.0, 600.0, vec![root, panel]))
        .unwrap();

    assert_eq!(
        assignments,
        vec![
            LayoutAssignment {
                id: ObjectId::from_raw(0),
                rect: Rect::new(0.0, 0.0, 800.0, 600.0),
            },
            LayoutAssignment {
                id: ObjectId::from_raw(1),
                rect: Rect::new(0.0, 0.0, 800.0, 40.0),
            },
        ]
    );
}

#[test]
fn custom_object_types_are_first_class_layout_inputs() {
    let mut tree = ObjectTree::new();
    let root = tree
        .create(None, Rect::new(0.0, 0.0, 640.0, 480.0))
        .unwrap();
    let badge = tree
        .create(Some(root), Rect::new(0.0, 0.0, 1.0, 1.0))
        .unwrap();

    let mut inspector = Inspector::new();
    let badge_type = inspector
        .register_type(ObjectType::new(
            "badge",
            vec![
                AttributeDef::new("slot", AttributeKind::Int, json!(0)),
                AttributeDef::new("label", AttributeKind::String, json!("")),
            ],
        ))
        .unwrap();
    inspector.bind(badge, badge_type).unwrap();
    inspector.set(badge, "slot", json!(3)).unwrap();
    inspector.set(badge, "label", json!("alpha")).unwrap();

    let snapshot = LayoutScene::from_tree(&tree, &inspector, 300.0, 200.0);
    let root_view = snapshot
        .objects
        .iter()
        .find(|object| object.id == root)
        .unwrap();
    assert_eq!(root_view.type_name, "root");

    let badge_view = snapshot
        .objects
        .iter()
        .find(|object| object.id == badge)
        .unwrap();
    assert_eq!(badge_view.type_name, "badge");
    assert_eq!(badge_view.parent, Some(root));
    assert_eq!(badge_view.attributes.get("slot"), Some(&json!(3)));
    assert_eq!(
        badge_view
            .attributes
            .get("label")
            .and_then(|value| value.as_str()),
        Some("alpha")
    );

    let engine = LayoutEngine::new(
        r#"
        function layout(ctx)
            local rects = {}
            for _, object in ipairs(ctx.objects) do
                if object.type == "badge" and object.attributes.label == "alpha" then
                    rects[#rects + 1] = {
                        id = ctx.by_id[object.id].id,
                        x = object.attributes.slot * 10,
                        y = 0,
                        width = ctx.width / 3,
                        height = ctx.height,
                    }
                end
            end
            return rects
        end
        "#,
    )
    .unwrap();

    let assignments = engine.layout(&snapshot).unwrap();
    apply_assignments(&mut tree, &assignments).unwrap();

    assert_eq!(
        tree.object(badge).unwrap().rect(),
        Rect::new(30.0, 0.0, 100.0, 200.0)
    );
    assert_eq!(
        tree.object(root).unwrap().rect(),
        Rect::new(0.0, 0.0, 640.0, 480.0)
    );
}

#[test]
fn resize_produces_new_geometry() {
    let engine = LayoutEngine::new(
        r#"
        function layout(ctx)
            local rects = {}
            for _, object in ipairs(ctx.objects) do
                if object.type == "root" then
                    rects[#rects + 1] = {
                        id = object.id,
                        x = 0,
                        y = 0,
                        width = ctx.width,
                        height = ctx.height,
                    }
                elseif object.type == "panel" then
                    rects[#rects + 1] = {
                        id = object.id,
                        x = 0,
                        y = ctx.height - ctx.width / 10,
                        width = ctx.width,
                        height = ctx.width / 10,
                    }
                end
            end
            return rects
        end
        "#,
    )
    .unwrap();

    let objects = vec![
        view(0, None, "root", Rect::new(0.0, 0.0, 1.0, 1.0)),
        view(1, Some(0), "panel", Rect::new(0.0, 0.0, 1.0, 1.0)),
    ];

    let first = engine
        .layout(&scene(800.0, 600.0, objects.clone()))
        .unwrap();
    let second = engine.layout(&scene(1600.0, 900.0, objects)).unwrap();

    assert_eq!(first[0].rect, Rect::new(0.0, 0.0, 800.0, 600.0));
    assert_eq!(first[1].rect, Rect::new(0.0, 520.0, 800.0, 80.0));
    assert_eq!(second[0].rect, Rect::new(0.0, 0.0, 1600.0, 900.0));
    assert_eq!(second[1].rect, Rect::new(0.0, 740.0, 1600.0, 160.0));
    assert_ne!(first, second);
}

#[test]
fn lua_errors_leave_the_tree_untouched() {
    let scene = scene(
        100.0,
        100.0,
        vec![view(0, None, "root", Rect::new(1.0, 2.0, 3.0, 4.0))],
    );

    let erroring = LayoutEngine::new(
        r#"
        function layout(ctx)
            error("layout exploded")
        end
        "#,
    )
    .unwrap();
    assert!(matches!(
        erroring.layout(&scene),
        Err(LayoutError::Config(_))
    ));

    let mut tree = ObjectTree::new();
    let root = tree.create(None, Rect::new(1.0, 2.0, 3.0, 4.0)).unwrap();

    // `layout` did not produce assignments; a caller that stores them only on
    // success sees the original tree.
    let assignments = erroring.layout(&scene);
    assert!(assignments.is_err());
    assert_eq!(
        tree.object(root).unwrap().rect(),
        Rect::new(1.0, 2.0, 3.0, 4.0)
    );

    // A malformed result is rejected before anything is applied as well.
    let malformed = LayoutEngine::new(
        r#"
        function layout(ctx)
            return { { id = 0, x = 0, y = 0, width = 10 } }
        end
        "#,
    )
    .unwrap();
    assert!(matches!(
        malformed.layout(&scene),
        Err(LayoutError::InvalidResult(_))
    ));
    assert_eq!(
        tree.object(root).unwrap().rect(),
        Rect::new(1.0, 2.0, 3.0, 4.0)
    );
}

#[test]
fn apply_assignments_is_all_or_nothing() {
    let mut tree = ObjectTree::new();
    let root = tree.create(None, Rect::new(1.0, 2.0, 3.0, 4.0)).unwrap();

    let assignments = vec![
        LayoutAssignment {
            id: root,
            rect: Rect::new(10.0, 20.0, 30.0, 40.0),
        },
        LayoutAssignment {
            id: ObjectId::from_raw(999),
            rect: Rect::new(0.0, 0.0, 1.0, 1.0),
        },
    ];

    assert!(apply_assignments(&mut tree, &assignments).is_err());
    assert_eq!(
        tree.object(root).unwrap().rect(),
        Rect::new(1.0, 2.0, 3.0, 4.0)
    );
}

#[test]
fn budget_exhaustion_is_an_error_not_a_panic() {
    let engine = LayoutEngine::new(
        r#"
        function layout(ctx)
            while true do end
        end
        "#,
    )
    .unwrap();
    let scene = scene(
        10.0,
        10.0,
        vec![view(0, None, "root", Rect::new(0.0, 0.0, 1.0, 1.0))],
    );
    assert!(engine.layout(&scene).is_err());
}

#[test]
fn missing_entry_point_is_reported() {
    assert!(matches!(
        LayoutEngine::new("config = { name = 'no layout here' }"),
        Err(LayoutError::MissingEntryPoint)
    ));
}

#[test]
fn log_messages_are_forwarded() {
    let engine = LayoutEngine::new(
        r#"
        function layout(ctx)
            wm.log("layout pass")
            return nil
        end
        "#,
    )
    .unwrap();
    let scene = scene(10.0, 10.0, Vec::new());
    assert!(engine.layout(&scene).unwrap().is_empty());
    assert_eq!(engine.take_logs(), vec!["layout pass".to_owned()]);
}
