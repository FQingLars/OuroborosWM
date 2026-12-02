use std::collections::BTreeMap;

use ouroboroswm_core::Rect;
use ouroboroswm_inspect::{AttributeDef, AttributeKind, ObjectType, TypeRegistry};
use ouroboroswm_style::Layer;
use ouroboroswm_ui_ir::{
    ChangeSet, Effect, EffectBatch, EventHandlerSpec, GeometryBatch, GeometryProposal, IrError,
    NodeSpec, StableKey, StyleRuleSpec, StyleSheetSpec, TreeSpec, Validator,
};
use serde_json::{Value, json};

fn key(value: &str) -> StableKey {
    StableKey::new(value).unwrap()
}

fn registry() -> TypeRegistry {
    let mut registry = TypeRegistry::new();
    registry
        .register(ObjectType::new(
            "window",
            vec![
                AttributeDef::new("title", AttributeKind::String, json!("")),
                AttributeDef::new("visible", AttributeKind::Bool, json!(true)),
                AttributeDef::new("background", AttributeKind::Color, json!("#000000")),
                AttributeDef::new("app_id", AttributeKind::String, json!("")).read_only(),
            ],
        ))
        .unwrap();
    registry
        .register(ObjectType::new(
            "panel",
            vec![
                AttributeDef::new("background", AttributeKind::Color, json!("#111111")),
                AttributeDef::new("thickness", AttributeKind::Float, json!(32.0)),
            ],
        ))
        .unwrap();
    registry
        .register(ObjectType::new(
            "button",
            vec![
                AttributeDef::new("label", AttributeKind::String, json!("")),
                AttributeDef::new("background", AttributeKind::Color, json!("#222222")),
            ],
        ))
        .unwrap();
    registry
}

fn validator() -> Validator {
    Validator::new(registry()).unwrap()
}

fn tree() -> TreeSpec {
    let mut tree = TreeSpec::new();
    tree.push(NodeSpec::new(key("root"), "window").with_rect(Rect::new(0.0, 0.0, 800.0, 600.0)));
    tree.push(
        NodeSpec::new(key("panel"), "panel")
            .with_parent(key("root"))
            .with_rect(Rect::new(0.0, 0.0, 800.0, 32.0))
            .with_attribute("background", json!("#1e1e2e")),
    );
    tree.push(
        NodeSpec::new(key("button"), "button")
            .with_parent(key("panel"))
            .with_rect(Rect::new(8.0, 4.0, 80.0, 24.0))
            .with_classes(["primary"]),
    );
    tree
}

fn declaration(property: &str, value: Value) -> BTreeMap<String, Value> {
    let mut declarations = BTreeMap::new();
    declarations.insert(property.to_owned(), value);
    declarations
}

fn rule(selector: &str, property: &str, value: Value) -> StyleRuleSpec {
    StyleRuleSpec::new(Layer::Theme, selector, declaration(property, value)).unwrap()
}

#[test]
fn stable_keys_reject_empty_and_control_characters() {
    assert_eq!(StableKey::new(""), Err(IrError::EmptyKey));
    assert_eq!(StableKey::new("bad\nkey"), Err(IrError::ControlInKey));
    assert_eq!(StableKey::new("panel/menu").unwrap().as_str(), "panel/menu");
}

#[test]
fn tree_accepts_unique_keys_and_existing_parents() {
    validator().validate_tree(&tree()).unwrap();
}

#[test]
fn tree_rejects_duplicate_keys() {
    let mut tree = tree();
    tree.push(NodeSpec::new(key("panel"), "panel"));
    assert_eq!(
        validator().validate_tree(&tree),
        Err(IrError::DuplicateKey("panel".to_owned()))
    );
}

#[test]
fn tree_rejects_unknown_parents_and_cycles() {
    let mut missing = TreeSpec::new();
    missing.push(NodeSpec::new(key("child"), "panel").with_parent(key("ghost")));
    assert!(matches!(
        validator().validate_tree(&missing),
        Err(IrError::UnknownParent { key, parent })
            if key == "child" && parent == "ghost"
    ));

    let mut cycle = TreeSpec::new();
    cycle.push(NodeSpec::new(key("a"), "panel").with_parent(key("b")));
    cycle.push(NodeSpec::new(key("b"), "panel").with_parent(key("a")));
    assert!(matches!(
        validator().validate_tree(&cycle),
        Err(IrError::ParentCycle(_))
    ));
}

#[test]
fn tree_rejects_unknown_types_attributes_and_values() {
    let mut unknown_type = TreeSpec::new();
    unknown_type.push(NodeSpec::new(key("x"), "not-a-type"));
    assert_eq!(
        validator().validate_tree(&unknown_type),
        Err(IrError::UnknownType("not-a-type".to_owned()))
    );

    let mut unknown_attribute = TreeSpec::new();
    unknown_attribute.push(NodeSpec::new(key("x"), "panel").with_attribute("nope", json!(true)));
    assert!(matches!(
        validator().validate_tree(&unknown_attribute),
        Err(IrError::UnknownAttribute { type_name, attribute })
            if type_name == "panel" && attribute == "nope"
    ));

    let mut invalid_value = TreeSpec::new();
    invalid_value.push(NodeSpec::new(key("x"), "panel").with_attribute("thickness", json!("wide")));
    assert!(matches!(
        validator().validate_tree(&invalid_value),
        Err(IrError::InvalidValue { type_name, attribute, .. })
            if type_name == "panel" && attribute == "thickness"
    ));
}

#[test]
fn style_rules_validate_properties_selectors_and_values() {
    let validator = validator();
    let mut sheet = StyleSheetSpec::new();
    sheet.push(rule(".primary", "background", json!("#89b4fa")));
    sheet.push(rule("panel", "thickness", json!(36.0)));
    validator.validate_styles(&sheet).unwrap();

    let mut unknown = StyleSheetSpec::new();
    unknown.push(rule(".primary", "shadow", json!(true)));
    assert_eq!(
        validator.validate_styles(&unknown),
        Err(IrError::UnknownProperty("shadow".to_owned()))
    );

    let mut invalid = StyleSheetSpec::new();
    invalid.push(rule(".primary", "background", json!("blue")));
    assert!(matches!(
        validator.validate_styles(&invalid),
        Err(IrError::InvalidPropertyValue { property, .. }) if property == "background"
    ));

    let error = StyleRuleSpec::new(
        Layer::Theme,
        "[data-x]",
        declaration("background", json!("#000000")),
    )
    .unwrap_err();
    assert!(matches!(error, IrError::InvalidSelector { .. }));
}

#[test]
fn effects_are_validated_before_any_apply() {
    let validator = validator();
    let tree = tree();

    let mut valid = EffectBatch::new();
    valid.push(Effect::SetAttribute {
        target: key("root"),
        property: "title".to_owned(),
        value: json!("Main"),
    });
    valid.push(Effect::SetVisible {
        target: key("panel"),
        visible: false,
    });
    valid.push(Effect::Focus {
        target: Some(key("button")),
    });
    valid.push(Effect::Raise {
        target: key("button"),
    });
    valid.push(Effect::Close {
        target: key("button"),
    });
    valid.push(Effect::RequestFrame {
        target: key("panel"),
    });
    valid.push(Effect::CapturePointer {
        target: key("button"),
        capture: true,
    });
    validator.validate_effects(&tree, &valid).unwrap();

    let mut unknown = EffectBatch::new();
    unknown.push(Effect::SetVisible {
        target: key("ghost"),
        visible: true,
    });
    assert!(matches!(
        validator.validate_effects(&tree, &unknown),
        Err(IrError::UnknownTarget { key, .. }) if key == "ghost"
    ));

    let mut read_only = EffectBatch::new();
    read_only.push(Effect::SetAttribute {
        target: key("root"),
        property: "app_id".to_owned(),
        value: json!("kitty"),
    });
    assert!(matches!(
        validator.validate_effects(&tree, &read_only),
        Err(IrError::ReadOnlyAttribute { attribute, .. }) if attribute == "app_id"
    ));

    let mut invalid = EffectBatch::new();
    invalid.push(Effect::SetAttribute {
        target: key("root"),
        property: "title".to_owned(),
        value: json!(42),
    });
    assert!(matches!(
        validator.validate_effects(&tree, &invalid),
        Err(IrError::InvalidValue { attribute, .. }) if attribute == "title"
    ));
}

#[test]
fn geometry_requires_known_targets_and_finite_non_negative_rects() {
    let validator = validator();
    let tree = tree();

    let mut valid = GeometryBatch::new();
    valid.push(GeometryProposal {
        target: key("button"),
        rect: Rect::new(0.0, 0.0, 0.0, 0.0),
    });
    validator.validate_geometry(&tree, &valid).unwrap();

    let mut negative = GeometryBatch::new();
    negative.push(GeometryProposal {
        target: key("button"),
        rect: Rect::new(0.0, 0.0, -1.0, 10.0),
    });
    assert!(matches!(
        validator.validate_geometry(&tree, &negative),
        Err(IrError::InvalidGeometry { .. })
    ));

    let mut missing = GeometryBatch::new();
    missing.push(GeometryProposal {
        target: key("ghost"),
        rect: Rect::new(0.0, 0.0, 10.0, 10.0),
    });
    assert!(matches!(
        validator.validate_geometry(&tree, &missing),
        Err(IrError::UnknownTarget { .. })
    ));
}

#[test]
fn change_set_only_returns_a_token_after_every_layer_passes() {
    let validator = validator();
    let mut styles = StyleSheetSpec::new();
    styles.push(rule(".primary", "background", json!("#89b4fa")));
    let mut effects = EffectBatch::new();
    effects.push(Effect::SetAttribute {
        target: key("button"),
        property: "label".to_owned(),
        value: json!("Menu"),
    });
    let change = ChangeSet {
        tree: tree(),
        styles,
        effects,
        geometry: GeometryBatch::new(),
    };
    let validated = validator.validate_change_set(change).unwrap();
    assert_eq!(validated.as_inner().tree.len(), 3);

    let mut broken = tree();
    broken.push(NodeSpec::new(key("broken"), "panel").with_parent(key("ghost")));
    let change = ChangeSet {
        tree: broken,
        ..ChangeSet::default()
    };
    assert!(matches!(
        validator.validate_change_set(change),
        Err(IrError::UnknownParent { .. })
    ));
}

#[test]
fn conflicting_property_kinds_are_a_load_error() {
    let mut registry = TypeRegistry::new();
    registry
        .register(ObjectType::new(
            "a",
            vec![AttributeDef::new("x", AttributeKind::String, json!(""))],
        ))
        .unwrap();
    registry
        .register(ObjectType::new(
            "b",
            vec![AttributeDef::new("x", AttributeKind::Bool, json!(false))],
        ))
        .unwrap();
    assert!(matches!(
        Validator::new(registry),
        Err(IrError::ConflictingPropertyKind(property)) if property == "x"
    ));
}

#[test]
fn handler_bindings_must_name_a_function() {
    assert!(EventHandlerSpec::new("click", "on_click").is_ok());
    assert_eq!(
        EventHandlerSpec::new("click", ""),
        Err(IrError::EmptyHandler("click".to_owned()))
    );
}
