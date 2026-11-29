//! Integration tests for the native CSS-like cascade engine.

use ouroboroswm_style::{
    Declaration, Layer, PropertyDefinition, PropertyRegistry, Rule, Selector, StyleEngine,
    StyleError, StyleSheet, StyleTarget,
};
use serde_json::{Value, json};

fn decl(name: &str, value: Value) -> Declaration {
    (name.to_owned(), value)
}

fn target(id: u64, type_name: &str, classes: &[&str], states: &[&str]) -> StyleTarget {
    StyleTarget::new(id, type_name)
        .with_classes(classes.iter().copied())
        .with_states(states.iter().copied())
}

fn rule(selector: &str, declarations: Vec<Declaration>) -> Rule {
    Rule::new(Selector::parse(selector).unwrap(), declarations)
}

fn registry() -> PropertyRegistry {
    let mut registry = PropertyRegistry::new();
    registry
        .register(PropertyDefinition::new("color", true, json!("black")))
        .unwrap();
    registry
        .register(PropertyDefinition::new("border", false, json!("none")))
        .unwrap();
    registry
}

fn engine_with(registry: PropertyRegistry) -> StyleEngine {
    StyleEngine::new().with_registry(registry)
}

fn color(style: &ouroboroswm_style::ComputedStyle) -> &Value {
    style.get("color").expect("color must be computed")
}

#[test]
fn layer_precedence_beats_specificity() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::Default,
        StyleSheet::with_rules(vec![rule("#1", vec![decl("color", json!("red"))])]),
    );
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("*", vec![decl("color", json!("blue"))])]),
    );

    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("blue"));
}

#[test]
fn all_three_layers_are_ordered_default_theme_user() {
    let mut engine = engine_with(registry());
    for (layer, value) in [
        (Layer::Default, json!("default")),
        (Layer::Theme, json!("theme")),
        (Layer::User, json!("user")),
    ] {
        engine.set_sheet(
            layer,
            StyleSheet::with_rules(vec![rule("panel", vec![decl("color", value)])]),
        );
    }

    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("user"));

    engine.set_sheet(Layer::User, StyleSheet::new());
    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("theme"));

    engine.set_sheet(Layer::Theme, StyleSheet::new());
    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("default"));
}

#[test]
fn specificity_id_beats_class_state_and_type() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::Theme,
        StyleSheet::with_rules(vec![
            rule("*", vec![decl("color", json!("universal"))]),
            rule("panel", vec![decl("color", json!("type"))]),
            rule(".box:active", vec![decl("color", json!("class-state"))]),
            rule("#1", vec![decl("color", json!("id"))]),
        ]),
    );

    let computed = engine
        .compute(&target(1, "panel", &["box"], &["active"]), None)
        .unwrap();
    assert_eq!(color(&computed), &json!("id"));
}

#[test]
fn specificity_class_and_state_beats_type() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::Theme,
        StyleSheet::with_rules(vec![
            rule("panel", vec![decl("color", json!("type"))]),
            rule(".box", vec![decl("color", json!("class"))]),
        ]),
    );

    let computed = engine
        .compute(&target(1, "panel", &["box"], &[]), None)
        .unwrap();
    assert_eq!(color(&computed), &json!("class"));

    engine.set_sheet(
        Layer::Theme,
        StyleSheet::with_rules(vec![
            rule("panel", vec![decl("color", json!("type"))]),
            rule("panel:active", vec![decl("color", json!("state"))]),
        ]),
    );
    let computed = engine
        .compute(&target(1, "panel", &[], &["active"]), None)
        .unwrap();
    assert_eq!(color(&computed), &json!("state"));
}

#[test]
fn source_order_breaks_ties() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::Theme,
        StyleSheet::with_rules(vec![
            rule("panel", vec![decl("color", json!("first"))]),
            rule(
                ".box",
                vec![decl("color", json!("ignored-later-specificity"))],
            ),
            rule("panel", vec![decl("color", json!("last"))]),
        ]),
    );

    // `.box` has higher specificity, so the later `panel` rule cannot win.
    let computed = engine
        .compute(&target(1, "panel", &["box"], &[]), None)
        .unwrap();
    assert_eq!(color(&computed), &json!("ignored-later-specificity"));

    engine.set_sheet(
        Layer::Theme,
        StyleSheet::with_rules(vec![
            rule("panel", vec![decl("color", json!("first"))]),
            rule("panel", vec![decl("color", json!("last"))]),
        ]),
    );
    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("last"));
}

#[test]
fn duplicate_declarations_in_one_rule_use_the_last_value() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule(
            "*",
            vec![decl("color", json!("first")), decl("color", json!("last"))],
        )]),
    );
    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("last"));
}

#[test]
fn descendant_and_child_combinators() {
    let grandparent = target(3, "panel", &[], &[]);
    let parent = target(2, "button", &[], &[]).with_parent(grandparent);
    let child = target(1, "text", &[], &[]).with_parent(parent);

    assert!(Selector::parse("panel text").unwrap().matches(&child));
    assert!(
        Selector::parse("panel button text")
            .unwrap()
            .matches(&child)
    );
    assert!(Selector::parse("button > text").unwrap().matches(&child));
    assert!(!Selector::parse("panel > text").unwrap().matches(&child));
    assert!(!Selector::parse("text > button").unwrap().matches(&child));

    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::Theme,
        StyleSheet::with_rules(vec![
            rule("panel > text", vec![decl("color", json!("child"))]),
            rule("panel text", vec![decl("color", json!("descendant"))]),
        ]),
    );
    let computed = engine.compute(&child, None).unwrap();
    assert_eq!(color(&computed), &json!("descendant"));
}

#[test]
fn state_and_universal_selectors() {
    let active = target(1, "panel", &[], &["active", "focused"]);
    assert!(Selector::parse("panel:active").unwrap().matches(&active));
    assert!(
        Selector::parse("panel:active:focused")
            .unwrap()
            .matches(&active)
    );
    assert!(Selector::parse("*").unwrap().matches(&active));
    assert!(!Selector::parse("panel:selected").unwrap().matches(&active));

    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::Default,
        StyleSheet::with_rules(vec![rule("*", vec![decl("color", json!("any"))])]),
    );
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule(
            "panel:active",
            vec![decl("color", json!("active"))],
        )]),
    );
    let computed = engine.compute(&active, None).unwrap();
    assert_eq!(color(&computed), &json!("active"));
}

#[test]
fn id_class_type_and_compound_selectors_match() {
    let node = target(7, "panel", &["box", "large"], &["hover"]);
    assert!(Selector::parse("#7").unwrap().matches(&node));
    assert!(!Selector::parse("#8").unwrap().matches(&node));
    assert!(
        Selector::parse("panel.box.large:hover")
            .unwrap()
            .matches(&node)
    );
    assert!(!Selector::parse(".box.panel").unwrap().matches(&node));
    assert!(Selector::parse("*.box").unwrap().matches(&node));
    assert!(!Selector::parse("button").unwrap().matches(&node));
}

#[test]
fn inheritance_applies_only_to_inheritable_properties() {
    let parent_target = target(2, "panel", &[], &[]);
    let child_target = target(1, "text", &[], &[]);

    let mut parent_engine = engine_with(registry());
    parent_engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![
            rule("panel", vec![decl("color", json!("red"))]),
            rule("panel", vec![decl("border", json!("solid"))]),
        ]),
    );
    let parent = parent_engine.compute(&parent_target, None).unwrap();

    let engine = engine_with(registry());
    let inherited = engine.compute(&child_target, Some(&parent)).unwrap();
    assert_eq!(color(&inherited), &json!("red"));
    assert_eq!(inherited.get("border"), Some(&json!("none")));

    let without_parent = engine.compute(&child_target, None).unwrap();
    assert_eq!(color(&without_parent), &json!("black"));
    assert_eq!(without_parent.get("border"), Some(&json!("none")));

    let mut with_own_rule = engine_with(registry());
    with_own_rule.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("text", vec![decl("color", json!("own"))])]),
    );
    let computed = with_own_rule.compute(&child_target, Some(&parent)).unwrap();
    assert_eq!(color(&computed), &json!("own"));
}

#[test]
fn empty_stylesheet_yields_registered_defaults() {
    let engine = engine_with(registry());
    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("black"));
    assert_eq!(computed.get("border"), Some(&json!("none")));
    assert_eq!(computed.get("unknown"), None);
}

#[test]
fn unregistered_properties_are_kept_without_inheritance() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("panel", vec![decl("opacity", json!(0.5))])]),
    );
    let parent = engine.compute(&target(2, "panel", &[], &[]), None).unwrap();
    let child = engine
        .compute(&target(1, "text", &[], &[]), Some(&parent))
        .unwrap();
    assert_eq!(child.get("opacity"), None);
}

#[test]
fn duplicate_property_registration_is_rejected() {
    let mut registry = registry();
    assert!(matches!(
        registry.register(PropertyDefinition::new("color", false, json!("white"))),
        Err(StyleError::DuplicateProperty { .. })
    ));
}

#[test]
fn variables_resolve_from_engine_and_layers() {
    let mut engine = engine_with(registry());
    engine.set_global_variable("accent", json!("green"));
    engine.set_variable(Layer::Default, "--accent", json!("red"));
    engine.set_variable(Layer::Theme, "--accent", json!("blue"));
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("*", vec![decl("color", json!("var(--accent)"))])]),
    );

    let node = target(1, "panel", &[], &[]);
    assert_eq!(color(&engine.compute(&node, None).unwrap()), &json!("blue"));

    engine.remove_variable(Layer::Theme, "--accent");
    assert_eq!(color(&engine.compute(&node, None).unwrap()), &json!("red"));

    engine.remove_variable(Layer::Default, "--accent");
    assert_eq!(
        color(&engine.compute(&node, None).unwrap()),
        &json!("green")
    );
}

#[test]
fn nested_variables_resolve() {
    let mut engine = engine_with(registry());
    engine.set_global_variable("--brand", json!("#123456"));
    engine.set_global_variable("--accent", json!("var(--brand)"));
    engine.set_global_variable("--color", json!("var(--accent)"));
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("*", vec![decl("color", json!("var(--color)"))])]),
    );

    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("#123456"));
}

#[test]
fn variables_in_defaults_and_inherited_values_are_resolved() {
    let mut registry = PropertyRegistry::new();
    registry
        .register(PropertyDefinition::new(
            "color",
            true,
            json!("var(--accent)"),
        ))
        .unwrap();
    let mut engine = engine_with(registry);
    engine.set_global_variable("--accent", json!("teal"));

    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("teal"));

    let child = engine
        .compute(&target(2, "text", &[], &[]), Some(&computed))
        .unwrap();
    assert_eq!(color(&child), &json!("teal"));
}

#[test]
fn missing_variable_is_an_error() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule(
            "*",
            vec![decl("color", json!("var(--missing)"))],
        )]),
    );
    let error = engine
        .compute(&target(1, "panel", &[], &[]), None)
        .unwrap_err();
    assert!(matches!(error, StyleError::UnknownVariable { .. }));
    assert!(error.to_string().contains("--missing"));
}

#[test]
fn variable_cycle_is_an_error() {
    let mut engine = engine_with(registry());
    engine.set_global_variable("--a", json!("var(--b)"));
    engine.set_global_variable("--b", json!("var(--a)"));
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("*", vec![decl("color", json!("var(--a)"))])]),
    );
    let error = engine
        .compute(&target(1, "panel", &[], &[]), None)
        .unwrap_err();
    assert!(matches!(error, StyleError::VariableCycle { .. }));
    assert!(error.to_string().contains("--a"));
}

#[test]
fn malformed_variable_reference_is_an_error() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("*", vec![decl("color", json!("var(nope)"))])]),
    );
    let error = engine
        .compute(&target(1, "panel", &[], &[]), None)
        .unwrap_err();
    assert!(matches!(error, StyleError::InvalidVariableReference { .. }));
}

#[test]
fn losing_rules_do_not_need_valid_variables() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![
            rule("#999", vec![decl("color", json!("var(--missing)"))]),
            rule("*", vec![decl("color", json!("ok"))]),
        ]),
    );
    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("ok"));
}

#[test]
fn invalid_selectors_are_rejected() {
    for input in [
        "",
        "   ",
        ">",
        "div >",
        "div > > panel",
        "div + panel",
        "div ~ panel",
        ".",
        "#",
        ":",
        "#abc",
        "div, panel",
        "div [attr]",
        "div!important",
    ] {
        let error = Selector::parse(input).unwrap_err();
        assert!(
            matches!(error, StyleError::InvalidSelector { .. }),
            "expected InvalidSelector for `{input}`, got {error:?}"
        );
        assert!(error.to_string().contains(input));
    }
}

#[test]
fn specificity_is_lexicographic() {
    let id = Selector::parse("#1").unwrap().specificity();
    let many_classes = Selector::parse(".a.b.c.d").unwrap().specificity();
    let classes_and_types = Selector::parse("panel.box:active").unwrap().specificity();
    let one_class = Selector::parse(".a").unwrap().specificity();
    let one_type = Selector::parse("panel").unwrap().specificity();
    let universal = Selector::parse("*").unwrap().specificity();

    assert!(id > many_classes);
    assert!(many_classes > classes_and_types);
    assert!(classes_and_types > one_class);
    assert!(one_class > one_type);
    assert!(one_type > universal);
}

#[test]
fn inline_declaration_beats_a_user_id_rule_and_removal_restores_it() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("#1", vec![decl("color", json!("red"))])]),
    );

    engine.set_inline(1, "color", json!("green"));
    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("green"));

    assert!(engine.remove_inline(1, "color"));
    assert!(!engine.remove_inline(1, "color"));
    let computed = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&computed), &json!("red"));
}

#[test]
fn inline_declarations_are_scoped_to_one_object() {
    let mut engine = engine_with(registry());
    engine.set_sheet(
        Layer::User,
        StyleSheet::with_rules(vec![rule("*", vec![decl("color", json!("red"))])]),
    );
    engine.set_inline(1, "color", json!("green"));

    let first = engine.compute(&target(1, "panel", &[], &[]), None).unwrap();
    let second = engine.compute(&target(2, "panel", &[], &[]), None).unwrap();
    assert_eq!(color(&first), &json!("green"));
    assert_eq!(color(&second), &json!("red"));

    assert!(engine.clear_inline(1));
    assert!(engine.inline(1).is_none());
    assert!(!engine.clear_inline(1));
}
