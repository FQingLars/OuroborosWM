use std::collections::HashMap;

use ouroboroswm_core::{ObjectId, ObjectTree, Rect};
use ouroboroswm_shell::Shell;
use ouroboroswm_ui::{
    ActionTarget, EffectIntent, EventKind, KeyMods, SessionAction, UiConfig, UiDrawCommand,
};
use ouroboroswm_ui_ir::StableKey;
use serde_json::{Value, json};

fn tree_and_shell() -> (ObjectTree, Shell, ouroboroswm_core::ObjectId) {
    let mut tree = ObjectTree::new();
    let root = tree
        .create(None, Rect::new(0.0, 0.0, 100.0, 100.0))
        .unwrap();
    (tree, Shell::new().unwrap(), root)
}

fn sets(
    outcome: &ouroboroswm_ui::BehaviorOutcome,
) -> Vec<(ActionTarget, String, serde_json::Value)> {
    outcome
        .effects
        .iter()
        .filter_map(|effect| match effect {
            EffectIntent::SetAttribute {
                target,
                property,
                value,
            } => Some((target.clone(), property.clone(), value.clone())),
            _ => None,
        })
        .collect()
}

fn actions(outcome: &ouroboroswm_ui::BehaviorOutcome) -> Vec<ouroboroswm_ui::WindowAction> {
    outcome
        .effects
        .iter()
        .filter_map(|effect| match effect {
            EffectIntent::Window(action) => Some(action.clone()),
            _ => None,
        })
        .collect()
}

fn has_effect(
    outcome: &ouroboroswm_ui::BehaviorOutcome,
    predicate: impl Fn(&EffectIntent) -> bool,
) -> bool {
    outcome.effects.iter().any(predicate)
}

const UI_SOURCE: &str = r##"
    function ui()
        wm.type("badge", {
            attributes = {
                { name = "label", kind = "string", default = "badge" },
                { name = "tone", kind = "enum", values = { "info", "warn" } },
            },
        })
        local panel = wm.spawn("panel", nil, {
            name = "panel",
            rect = { x = 0, y = 0, width = 100, height = 20 },
            attributes = { thickness = 20 },
        })
        wm.spawn("badge", panel, {
            name = "badge",
            rect = { x = 2, y = 4, width = 30, height = 10 },
            classes = { "hot" },
            states = { "active" },
            attributes = { label = "Hello" },
        })
        wm.style("theme", ".hot", { background = "#ff0000" })
        wm.variable(nil, "pad", 4)
    end
"##;

#[test]
fn loads_and_applies_types_nodes_and_styles() {
    let config = UiConfig::load(UI_SOURCE).unwrap();
    assert!(!config.is_empty());
    assert_eq!(config.nodes().len(), 2);
    assert_eq!(config.nodes()[0].key.as_str(), "panel");
    assert_eq!(
        config.nodes()[1].parent,
        Some(StableKey::new("panel").unwrap())
    );

    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();

    assert_eq!(applied.nodes.len(), 2);
    let panel = applied.by_name["panel"];
    let badge = applied.by_name["badge"];
    assert_eq!(tree.parent(badge).unwrap(), Some(panel));
    assert_eq!(
        shell.inspector().get(badge, "label").unwrap(),
        json!("Hello")
    );
    assert_eq!(shell.inspector().get(badge, "tone").unwrap(), json!("info"));
    assert_eq!(
        tree.object(badge).unwrap().rect(),
        Rect::new(2.0, 4.0, 30.0, 10.0)
    );

    let style = applied.styles.effective(badge).unwrap();
    assert_eq!(
        style.get("background").and_then(Value::as_str),
        Some("#ff0000")
    );
    assert!(applied.styles.engine().global_variable("pad").is_some());
}

#[test]
fn source_without_ui_is_empty() {
    let config = UiConfig::load("function layout(ctx) return {} end").unwrap();
    assert!(config.is_empty());
}

#[test]
fn unknown_attribute_fails_before_mutating_the_tree() {
    let source = r#"
        function ui()
            wm.spawn("panel", nil, {
                rect = { x = 0, y = 0, width = 10, height = 10 },
                attributes = { no_such_attribute = 1 },
            })
        end
    "#;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    assert!(config.apply(&mut tree, &mut shell, root).is_err());
    assert_eq!(tree.len(), 1);
}

#[test]
fn unknown_style_property_fails_before_mutating_the_tree() {
    let source = r#"
        function ui()
            wm.spawn("panel", nil, {
                name = "panel",
                rect = { x = 0, y = 0, width = 10, height = 10 },
            })
            wm.style("theme", ".panel", { no_such_style_property = 1 })
        end
    "#;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    assert!(config.apply(&mut tree, &mut shell, root).is_err());
    assert_eq!(tree.len(), 1);
}

#[test]
fn rejects_bad_types_and_forward_parents() {
    for source in [
        r#"function ui() wm.type("x", { attributes = { { name = "a", kind = "enum" } } }) end"#,
        r#"function ui() wm.type("x", { attributes = { { name = "a", kind = "nope" } } }) end"#,
        r#"function ui() wm.spawn("panel", 1, {}) end"#,
        r#"function ui() wm.spawn("panel", nil, { name = "a" }) wm.spawn("panel", nil, { name = "a" }) end"#,
    ] {
        assert!(
            UiConfig::load(source).is_err(),
            "source should fail: {source}"
        );
    }
}

#[test]
fn default_config_declares_the_shell_ui() {
    let config = UiConfig::load(include_str!("../../../assets/default.lua")).unwrap();
    assert_eq!(config.nodes().len(), 11);

    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let panel = applied.by_name["panel"];
    assert!(applied.by_name.contains_key("workspaces"));
    assert!(applied.by_name.contains_key("menu"));
    assert!(applied.by_name.contains_key("taskbar"));
    assert!(applied.by_name.contains_key("clock"));
    assert!(applied.by_name.contains_key("launcher"));
    assert!(applied.by_name.contains_key("launcher-scrim"));
    assert!(applied.by_name.contains_key("session"));
    assert!(applied.by_name.contains_key("session-menu"));
    assert!(
        !applied.by_name.contains_key("version-chip"),
        "the floating version chip belongs in the session menu footer"
    );

    assert_eq!(
        shell.inspector().get(panel, "thickness").unwrap(),
        json!(36.0)
    );
    let panel_style = applied.styles.effective(panel).unwrap();
    assert_eq!(
        panel_style.get("background").and_then(Value::as_str),
        Some("#1e1e2e")
    );

    let menu = applied.by_name["session-menu"];
    assert!(!tree.object(menu).unwrap().visible());
}

#[test]
fn wm_session_queues_actions_for_the_compositor() {
    let source = r#"
        function ui()
            wm.session("suspend")
        end
    "#;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    assert_eq!(
        applied.behavior.take_session_actions(),
        vec![SessionAction::Suspend]
    );
    assert!(applied.behavior.take_session_actions().is_empty());
}

#[test]
fn wm_session_rejects_unknown_actions_at_call_time() {
    for action in ["shutdown", "halt", "", "Reboot"] {
        let source = format!("function ui() wm.session({action:?}) end");
        assert!(
            UiConfig::load(&source).is_err(),
            "wm.session({action:?}) must be rejected"
        );
    }
}

#[test]
fn default_clock_formats_time_from_the_timer_event() {
    let config = UiConfig::load(include_str!("../../../assets/default.lua")).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let clock = applied.by_name["clock"];

    let outcome = applied
        .behavior
        .dispatch_timer(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            clock,
            1000.0,
        )
        .expect("clock declares on_timer");
    assert!(outcome.errors.is_empty());

    let commands = applied
        .behavior
        .draw(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            clock,
            100.0,
            100.0,
        )
        .expect("clock declares draw")
        .expect("draw returns commands");
    let text = commands
        .ops()
        .iter()
        .find_map(|command| match command {
            UiDrawCommand::Text { text, .. } => Some(text),
            _ => None,
        })
        .unwrap();
    assert_eq!(text.len(), 5, "24h clock should be HH:MM, got {text}");
    assert_eq!(text.as_bytes()[2], b':', "clock label must contain a colon");
}

fn names(applied: &ouroboroswm_ui::AppliedUi) -> HashMap<ObjectId, String> {
    applied
        .by_name
        .iter()
        .map(|(name, id)| (*id, name.clone()))
        .collect()
}

#[test]
fn node_handler_wins_and_bubbles_to_type_handler() {
    let source = r##"
        function ui()
            wm.type("row", {
                attributes = { { name = "background", kind = "color", default = "#000000" } },
                on_click = function(self, event)
                    return { consume = true, effects = { wm.effect.set(self.id, "background", "#00ff00") } }
                end,
            })
            wm.type("badge", {
                attributes = { { name = "label", kind = "string", default = "x" } },
                on_click = function(self, event)
                    return { consume = true, effects = { wm.effect.set(self.id, "background", "#ff0000") } }
                end,
            })
            local row = wm.spawn("row", nil, { name = "row", rect = { x = 0, y = 0, width = 40, height = 20 } })
            wm.spawn("badge", row, {
                name = "child",
                rect = { x = 1, y = 1, width = 10, height = 10 },
                on_click = function(self, event)
                    return { consume = false }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let names = names(&applied);
    let child = applied.by_name["child"];
    let row = applied.by_name["row"];

    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names,
        EventKind::Click,
        child,
        5.0,
        5.0,
        Some(1),
        None,
    );
    assert!(outcome.consumed);
    assert_eq!(
        sets(&outcome),
        vec![(
            ActionTarget::Object(row),
            "background".to_owned(),
            json!("#00ff00")
        )]
    );
}

#[test]
fn type_draw_returns_local_commands_and_bad_commands_isolate() {
    let source = r##"
        function ui()
            wm.type("badge", {
                attributes = { { name = "label", kind = "string", default = "x" } },
                draw = function(self, ctx)
                    return {
                        { x = 1, y = 2, width = 5, height = 6, color = "#ff0000" },
                        { text = self.attributes.label, x = 1, y = 2, size = 10, color = "#ffffff", z = 1 },
                    }
                end,
            })
            wm.spawn("badge", nil, {
                name = "badge",
                rect = { x = 10, y = 20, width = 30, height = 40 },
                attributes = { label = "hi" },
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let badge = applied.by_name["badge"];
    let names = names(&applied);

    let commands = applied
        .behavior
        .draw(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names,
            badge,
            100.0,
            100.0,
        )
        .unwrap()
        .unwrap();
    assert!(matches!(commands.ops()[0], UiDrawCommand::Rect { .. }));
    assert!(matches!(commands.ops()[1], UiDrawCommand::Text { .. }));

    let bad = r##"
        function ui()
            wm.type("badge", {
                draw = function(self, ctx)
                    return { { x = 0, y = 0, width = 1, height = 1, color = "not-a-color" } }
                end,
            })
            wm.spawn("badge", nil, { rect = { x = 0, y = 0, width = 10, height = 10 } })
        end
    "##;
    let bad = UiConfig::load(bad).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = bad.apply(&mut tree, &mut shell, root).unwrap();
    let badge = applied.nodes[0];
    assert!(
        applied
            .behavior
            .draw(
                &tree,
                shell.inspector(),
                Some(&applied.styles),
                &HashMap::new(),
                badge,
                10.0,
                10.0,
            )
            .unwrap()
            .is_err()
    );
}

#[test]
fn builtin_window_behavior_controls_open_draw_and_keys() {
    use ouroboroswm_ui::KeyMods;

    let source = r##"
        function ui()
            wm.behavior("window", {
                draw = function(self, ctx)
                    return { { texture = true, x = 1, y = 2, width = 10, height = 20, z = 3 } }
                end,
                on_window_open = function(self, event)
                    return { effects = { wm.effect.rect(self.id, { x = 7, y = 8, width = 300, height = 200 }), wm.effect.focus(self.id), wm.effect.raise(self.id) } }
                end,
                on_key_down = function(self, event)
                    if event.alt and event.key == 62 then
                        return { consume = true, effects = { wm.effect.close(self.id) } }
                    end
                end,
            })
            wm.spawn("window", nil, {
                name = "w",
                rect = { x = 0, y = 0, width = 100, height = 100 },
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let window = applied.by_name["w"];
    let names = names(&applied);

    let opened = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names,
        EventKind::WindowOpen,
        window,
        0.0,
        0.0,
        None,
        None,
    );
    assert!(has_effect(
        &opened,
        |effect| matches!(effect, EffectIntent::Focus { target: Some(ActionTarget::Object(id)) } if *id == window)
    ));
    assert!(has_effect(
        &opened,
        |effect| matches!(effect, EffectIntent::Raise { target: ActionTarget::Object(id) } if *id == window)
    ));
    assert!(has_effect(
        &opened,
        |effect| matches!(effect, EffectIntent::Rect { target: ActionTarget::Object(id), rect } if *id == window && *rect == Rect::new(7.0, 8.0, 300.0, 200.0))
    ));

    let commands = applied
        .behavior
        .draw(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names,
            window,
            100.0,
            100.0,
        )
        .unwrap()
        .unwrap();
    assert!(matches!(commands.ops()[0], UiDrawCommand::Surface { .. }));

    let keyed = applied.behavior.dispatch_with_mods(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names,
        EventKind::KeyDown,
        window,
        0.0,
        0.0,
        None,
        Some(62),
        KeyMods {
            alt: true,
            shift: false,
            ..KeyMods::default()
        },
    );
    assert!(keyed.consumed);
    assert!(has_effect(&keyed, |effect| matches!(
        effect,
        EffectIntent::Close { .. }
    )));
}

#[test]
fn window_minimize_request_is_parsed_dispatched_and_does_not_bubble() {
    let source = r##"
        function ui()
            local panel = wm.spawn("panel", nil, {
                name = "panel",
                rect = { x = 0, y = 0, width = 100, height = 100 },
                on_window_minimize_request = function(self, event)
                    -- Must not run: the request belongs to the window object.
                    return { consume = true, effects = { wm.effect.close(self.id) } }
                end,
            })
            wm.spawn("window", panel, {
                name = "w",
                rect = { x = 0, y = 10, width = 100, height = 90 },
                on_window_minimize_request = function(self, event)
                    return {
                        consume = true,
                        effects = {
                            wm.effect.window(self.id, { visible = false, set = { minimized = true } }),
                        },
                    }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let window = applied.by_name["w"];
    let names = names(&applied);

    assert_eq!(
        EventKind::WindowMinimizeRequest.name(),
        "window_minimize_request"
    );
    assert_eq!(
        EventKind::WindowMinimizeRequest.declaration_key(),
        "on_window_minimize_request"
    );

    let outcome = applied.behavior.dispatch_direct(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names,
        EventKind::WindowMinimizeRequest,
        window,
        50.0,
        50.0,
        None,
        None,
        KeyMods::default(),
    );
    assert!(outcome.consumed);
    assert!(
        !has_effect(&outcome, |effect| matches!(
            effect,
            EffectIntent::Close { .. }
        )),
        "the panel handler must not receive the event"
    );
    let actions = actions(&outcome);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].id, ActionTarget::Object(window));
    assert_eq!(actions[0].visible, Some(false));
    assert_eq!(actions[0].set.get("minimized"), Some(&json!(true)));
}

#[test]
fn global_handlers_receive_windows_and_return_actions() {
    let source = r##"
        function ui()
            wm.spawn("window", nil, {
                name = "w",
                rect = { x = 3, y = 4, width = 50, height = 40 },
            })
            wm.global({
                on_key_down = function(event)
                    local first = event.windows[1]
                    return {
                        consume = true,
                        effects = {
                            wm.effect.focus(first.id),
                            wm.effect.window(first.id, { visible = false }),
                            wm.effect.focus(0),
                        },
                    }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let window = applied.by_name["w"];
    tree.set_focus(Some(window)).unwrap();
    let names = names(&applied);

    let outcome = applied.behavior.dispatch_global(
        &tree,
        shell.inspector(),
        &names,
        EventKind::KeyDown,
        10.0,
        10.0,
        None,
        Some(15),
        KeyMods {
            alt: true,
            shift: false,
            ..KeyMods::default()
        },
    );
    assert!(outcome.consumed);
    assert!(has_effect(
        &outcome,
        |effect| matches!(effect, EffectIntent::Focus { target: Some(ActionTarget::Object(id)) } if *id == window)
    ));
    let actions = actions(&outcome);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].id, ActionTarget::Object(window));
    assert_eq!(actions[0].visible, Some(false));
    assert!(has_effect(
        &outcome,
        |effect| matches!(effect, EffectIntent::Focus { target: Some(ActionTarget::Object(id)) } if id.get() == 0)
    ));
}

#[test]
fn window_actions_accept_stable_spawn_keys() {
    let source = r##"
        function ui()
            wm.type("probe", { attributes = {} })
            wm.spawn("probe", nil, {
                name = "target",
                rect = { x = 3, y = 4, width = 50, height = 40 },
            })
            wm.global({
                on_key_down = function(event)
                    return {
                        consume = true,
                        effects = { wm.effect.window("target", { visible = false }) },
                    }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let target = applied.by_name["target"];
    assert!(
        applied
            .declarations
            .contains_key(&StableKey::new("target").unwrap())
    );
    let outcome = applied.behavior.dispatch_global(
        &tree,
        shell.inspector(),
        &names(&applied),
        EventKind::KeyDown,
        10.0,
        10.0,
        None,
        Some(15),
        KeyMods::default(),
    );
    let actions = actions(&outcome);
    assert_eq!(actions.len(), 1);
    assert_eq!(
        actions[0].id,
        ActionTarget::Key(StableKey::new("target").unwrap())
    );
    assert_eq!(
        applied.declarations.get(&StableKey::new("target").unwrap()),
        Some(&target)
    );
}

#[test]
fn global_handlers_see_shift_and_window_attributes_and_return_sets() {
    let source = r##"
        function ui()
            wm.spawn("window", nil, {
                name = "w",
                rect = { x = 3, y = 4, width = 50, height = 40 },
                attributes = { workspace = 2, minimized = true },
            })
            wm.global({
                on_key_down = function(event)
                    local first = event.windows[1]
                    return {
                        consume = event.shift,
                        effects = {
                            wm.effect.window(first.id, {
                                set = {
                                    workspace = first.attributes.workspace + 1,
                                    minimized = not first.attributes.minimized,
                                },
                            }),
                        },
                    }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let window = applied.by_name["w"];
    tree.set_focus(Some(window)).unwrap();
    let names = names(&applied);

    let outcome = applied.behavior.dispatch_global(
        &tree,
        shell.inspector(),
        &names,
        EventKind::KeyDown,
        10.0,
        10.0,
        None,
        Some(15),
        KeyMods {
            alt: true,
            shift: true,
            ..KeyMods::default()
        },
    );
    assert!(outcome.consumed);
    let actions = actions(&outcome);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].id, ActionTarget::Object(window));
    assert_eq!(actions[0].set.get("workspace"), Some(&json!(3)));
    assert_eq!(actions[0].set.get("minimized"), Some(&json!(false)));
}

#[test]
fn global_handler_results_parse_request_frame_and_animate() {
    let source = r##"
        function ui()
            wm.global({
                on_key_down = function(event)
                    return {
                        consume = true,
                        effects = {
                            wm.effect.request_frame(0),
                            wm.effect.window(0, { visible = false, animate = true }),
                        },
                    }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let names = names(&applied);

    let outcome = applied.behavior.dispatch_global(
        &tree,
        shell.inspector(),
        &names,
        EventKind::KeyDown,
        10.0,
        10.0,
        None,
        Some(15),
        KeyMods::default(),
    );
    assert!(outcome.consumed);
    assert!(has_effect(&outcome, |effect| matches!(
        effect,
        EffectIntent::RequestFrame { .. }
    )));
    let actions = actions(&outcome);
    assert_eq!(actions.len(), 1);
    assert!(actions[0].animate);
}

#[test]
fn global_handlers_see_ctrl_and_super_modifiers() {
    let source = r##"
        function ui()
            wm.global({
                on_key_down = function(event)
                    return { consume = event.ctrl and event.super }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let names = names(&applied);

    let outcome = applied.behavior.dispatch_global(
        &tree,
        shell.inspector(),
        &names,
        EventKind::KeyDown,
        10.0,
        10.0,
        None,
        Some(46),
        KeyMods {
            ctrl: true,
            super_key: true,
            ..KeyMods::default()
        },
    );
    assert!(outcome.consumed);

    let plain = applied.behavior.dispatch_global(
        &tree,
        shell.inspector(),
        &names,
        EventKind::KeyDown,
        10.0,
        10.0,
        None,
        Some(46),
        KeyMods::default(),
    );
    assert!(!plain.consumed);
}

#[test]
fn global_handlers_see_layout_aware_key_text() {
    let source = r##"
        function ui()
            wm.global({
                on_key_down = function(event)
                    return { consume = event.text == "п" }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let names = names(&applied);

    let cyrillic = applied.behavior.dispatch_global(
        &tree,
        shell.inspector(),
        &names,
        EventKind::KeyDown,
        10.0,
        10.0,
        None,
        Some(33),
        KeyMods {
            text: Some('п'),
            ..KeyMods::default()
        },
    );
    assert!(cyrillic.consumed);

    let latin = applied.behavior.dispatch_global(
        &tree,
        shell.inspector(),
        &names,
        EventKind::KeyDown,
        10.0,
        10.0,
        None,
        Some(33),
        KeyMods {
            text: Some('f'),
            ..KeyMods::default()
        },
    );
    assert!(!latin.consumed);
}

#[test]
fn pointer_capture_and_screen_size_reach_lua_handlers() {
    let source = r##"
        function ui()
            wm.type("grip", {
                attributes = {
                    { name = "seen_width", kind = "float", default = 0 },
                },
                on_pointer_down = function(self, event)
                    return {
                        consume = true,
                        effects = {
                            wm.effect.capture(event.target, true),
                            wm.effect.set(event.target, "seen_width", event.screen.width),
                        },
                    }
                end,
            })
            wm.spawn("grip", nil, {
                name = "grip",
                rect = { x = 10, y = 10, width = 50, height = 50 },
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let grip = applied.by_name["grip"];
    let names = names(&applied);

    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names,
        EventKind::PointerDown,
        grip,
        20.0,
        20.0,
        Some(0x110),
        None,
    );
    assert!(outcome.consumed);
    assert!(has_effect(&outcome, |effect| matches!(
        effect,
        EffectIntent::Capture { capture: true, .. }
    )));
    let sets = sets(&outcome);
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].2, json!(100.0));
}

#[test]
fn behavior_for_an_unknown_type_fails_at_apply() {
    let config =
        UiConfig::load(r#"function ui() wm.behavior("nope", { on_click = function() end }) end"#)
            .unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    assert!(config.apply(&mut tree, &mut shell, root).is_err());
}

#[test]
fn materials_are_read_through_the_asset_whitelist() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ouroboroswm-ui-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("v.spv"), [1_u8, 2, 3, 4]).unwrap();
    std::fs::write(dir.join("f.spv"), [5_u8, 6, 7, 8]).unwrap();

    let source = r#"
        function ui()
            wm.material("solid", { vertex = "v.spv", fragment = "f.spv" })
        end
    "#;
    let config = UiConfig::load_with_assets(source, Some(dir.clone())).unwrap();
    assert_eq!(config.materials().len(), 1);
    assert_eq!(config.materials()[0].vertex_spv, vec![1, 2, 3, 4]);

    assert!(
        UiConfig::load_with_assets(
            r#"function ui() wm.material("x", { vertex = "../v.spv", fragment = "f.spv" }) end"#,
            Some(dir.clone())
        )
        .is_err()
    );
    assert!(UiConfig::load_with_assets(
        r#"function ui() wm.material("x", { vertex = "v.spv", fragment = "f.spv" }) wm.material("x", { vertex = "v.spv", fragment = "f.spv" }) end"#,
        Some(dir.clone())
    )
    .is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn images_are_decoded_and_read_through_the_asset_whitelist() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ouroboroswm-img-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wallpaper = include_bytes!("../../../assets/wallpaper.png");
    std::fs::write(dir.join("bg.png"), wallpaper).unwrap();
    std::fs::write(dir.join("broken.png"), b"not a png").unwrap();

    let source = r#"
        function ui()
            wm.image("bg", "bg.png")
        end
    "#;
    let config = UiConfig::load_with_assets(source, Some(dir.clone())).unwrap();
    assert_eq!(config.images().len(), 1);
    let image = &config.images()[0];
    assert_eq!(image.name, "bg");
    assert_eq!((image.width, image.height), (256, 144));
    assert_eq!(image.pixels.len(), 256 * 144 * 4);
    assert!(
        image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] == 255)
    );

    assert!(
        UiConfig::load_with_assets(
            r#"function ui() wm.image("x", "../bg.png") end"#,
            Some(dir.clone())
        )
        .is_err()
    );
    assert!(
        UiConfig::load_with_assets(
            r#"function ui() wm.image("x", "bg.png") wm.image("x", "bg.png") end"#,
            Some(dir.clone())
        )
        .is_err()
    );
    assert!(
        UiConfig::load_with_assets(
            r#"function ui() wm.image("", "bg.png") end"#,
            Some(dir.clone())
        )
        .is_err()
    );
    assert!(
        UiConfig::load_with_assets(
            r#"function ui() wm.image("x", "broken.png") end"#,
            Some(dir.clone())
        )
        .is_err()
    );
    assert!(
        UiConfig::load_with_assets(
            r#"function ui() wm.image("x", "missing.png") end"#,
            Some(dir)
        )
        .is_err()
    );
}

#[test]
fn draw_image_commands_validate_rect_tint_and_name() {
    let source = r##"
        function ui()
            wm.type("badge", {
                draw = function(self)
                    return {
                        { image = "icon-terminal", x = 2, y = 3, width = 16, height = 16, z = 4 },
                        { image = "icon-files", x = 30, y = 3, width = 12, height = 12, tint = "#ff0000" },
                    }
                end,
            })
            wm.spawn("badge", nil, { rect = { x = 0, y = 0, width = 40, height = 20 } })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let badge = applied.nodes[0];
    let commands = applied
        .behavior
        .draw(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &HashMap::new(),
            badge,
            40.0,
            20.0,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        commands.ops()[0].clone(),
        UiDrawCommand::Image {
            name: "icon-terminal".to_owned(),
            rect: Rect::new(2.0, 3.0, 16.0, 16.0),
            tint: "#ffffff".to_owned(),
            z: 4,
        }
    );
    assert!(matches!(
        &commands.ops()[1],
        UiDrawCommand::Image { name, tint, z, .. }
            if name == "icon-files" && tint == "#ff0000" && *z == 0
    ));

    for command in [
        "{ image = \"x\", x = 0, y = 0, width = 0, height = 10 }",
        "{ image = \"x\", x = 0, y = 0, width = -1, height = 10 }",
        "{ image = \"x\", x = 0, y = 0, width = 10, height = 10, tint = \"not-a-color\" }",
        "{ image = \"\", x = 0, y = 0, width = 10, height = 10 }",
        "{ image = \"x\", x = 0, y = 0, width = 10 }",
    ] {
        let source = format!(
            r##"
            function ui()
                wm.type("badge", {{
                    draw = function(self) return {{ {command} }} end,
                }})
                wm.spawn("badge", nil, {{ rect = {{ x = 0, y = 0, width = 10, height = 10 }} }})
            end
        "##
        );
        let config = UiConfig::load(&source).unwrap();
        let (mut tree, mut shell, root) = tree_and_shell();
        let applied = config.apply(&mut tree, &mut shell, root).unwrap();
        let badge = applied.nodes[0];
        assert!(
            applied
                .behavior
                .draw(
                    &tree,
                    shell.inspector(),
                    Some(&applied.styles),
                    &HashMap::new(),
                    badge,
                    10.0,
                    10.0,
                )
                .unwrap()
                .is_err(),
            "`{command}` must be rejected"
        );
    }
}

#[test]
fn builtin_icons_are_embedded_and_decodable() {
    for name in ["icon-terminal", "icon-files", "icon-browser"] {
        let bytes = ouroboroswm_ui::builtin_image_bytes(name)
            .unwrap_or_else(|| panic!("builtin {name} is missing"));
        assert!(bytes.starts_with(b"\x89PNG"));
    }
    assert!(ouroboroswm_ui::builtin_image_bytes("icon-nope").is_none());

    let source = r#"
        function ui()
            wm.image("icon-terminal", "builtin:icon-terminal")
            wm.image("icon-files", "builtin:icon-files")
            wm.image("icon-browser", "builtin:icon-browser")
        end
    "#;
    let config = UiConfig::load(source).unwrap();
    assert_eq!(config.images().len(), 3);
    for image in config.images() {
        assert_eq!((image.width, image.height), (24, 24), "{}", image.name);
        assert_eq!(image.pixels.len(), 24 * 24 * 4);
        assert!(
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] > 0),
            "{} must not be fully transparent",
            image.name
        );
        assert!(
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] == 0),
            "{} should keep a transparent background",
            image.name
        );
    }
}

#[test]
fn builtin_images_are_embedded_and_addressable() {
    assert!(ouroboroswm_ui::builtin_image_bytes("wallpaper").is_some());
    assert!(ouroboroswm_ui::builtin_image_bytes("nope").is_none());

    let config =
        UiConfig::load(r#"function ui() wm.image("wallpaper", "builtin:wallpaper") end"#).unwrap();
    assert!(!config.is_empty());
    let image = &config.images()[0];
    assert_eq!(image.name, "wallpaper");
    assert!(image.width > 0 && image.height > 0);
    assert_eq!(
        image.pixels.len(),
        image.width as usize * image.height as usize * 4
    );

    assert!(
        UiConfig::load(r#"function ui() wm.image("x", "builtin:unknown") end"#).is_err(),
        "unknown builtin image names must fail at load time"
    );
}

fn frame_source(handler: &str) -> String {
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

fn apply_frame_source(handler: &str) -> (ObjectTree, Shell, ouroboroswm_ui::AppliedUi) {
    let config = UiConfig::load(&frame_source(handler)).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    (tree, shell, applied)
}

#[test]
fn on_frame_is_registered_for_types_and_nodes_and_receives_dt() {
    let (tree, shell, applied) = apply_frame_source(
        r##"function(self, event)
            return { effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + event.dt_ms) } }
        end"##,
    );
    let ticker = applied.by_name["ticker"];
    assert!(applied.behavior.has_frame_handlers());
    assert!(applied.behavior.is_frame_target(shell.inspector(), ticker));

    let outcome = applied
        .behavior
        .dispatch_frame(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            16.5,
        )
        .expect("ticker declares on_frame");
    assert!(!outcome.stop);
    assert!(outcome.errors.is_empty());
    assert_eq!(
        sets(&outcome),
        vec![(
            ActionTarget::Object(ticker),
            "phase".to_owned(),
            json!(16.5)
        )]
    );
}

#[test]
fn on_frame_false_stop_and_errors_are_isolated() {
    let (tree, shell, applied) = apply_frame_source(r#"function(self, event) return false end"#);
    let ticker = applied.by_name["ticker"];
    let outcome = applied
        .behavior
        .dispatch_frame(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            10.0,
        )
        .unwrap();
    assert!(outcome.stop);

    let (tree, shell, applied) =
        apply_frame_source(r#"function(self, event) error("frame boom") end"#);
    let ticker = applied.by_name["ticker"];
    let outcome = applied
        .behavior
        .dispatch_frame(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            10.0,
        )
        .unwrap();
    assert!(outcome.stop);
    assert!(!outcome.errors.is_empty());
}

#[test]
fn on_frame_table_reuses_outcome_fields_and_stop_flag() {
    let (tree, shell, applied) = apply_frame_source(
        r##"function(self, event)
            return {
                stop = true,
                consume = true,
                effects = {
                    wm.effect.rect(self.id, { x = 3, y = 4, width = 10, height = 10 }),
                    wm.effect.set(self.id, "phase", 7),
                },
            }
        end"##,
    );
    let ticker = applied.by_name["ticker"];
    let outcome = applied
        .behavior
        .dispatch_frame(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            10.0,
        )
        .unwrap();
    assert!(outcome.stop);
    assert!(outcome.consumed);
    assert!(has_effect(
        &outcome,
        |effect| matches!(effect, EffectIntent::Rect { rect, .. } if *rect == Rect::new(3.0, 4.0, 10.0, 10.0))
    ));
    assert_eq!(
        sets(&outcome),
        vec![(ActionTarget::Object(ticker), "phase".to_owned(), json!(7))]
    );
}

#[test]
fn window_resize_requests_reach_lua_with_edges_and_do_not_bubble() {
    let source = r#"
        function ui()
            wm.type("grip", {
                attributes = { { name = "edges", kind = "string", default = "" } },
                on_window_resize_request = function(self, event)
                    return { consume = true, effects = { wm.effect.set(self.id, "edges", event.edges) } }
                end,
            })
            wm.spawn("grip", nil, { name = "grip", rect = { x = 0, y = 0, width = 10, height = 10 } })
        end
    "#;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let grip = applied.by_name["grip"];

    let outcome = applied.behavior.dispatch_window_request(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names(&applied),
        EventKind::WindowResizeRequest,
        grip,
        5.0,
        5.0,
        Some("bottom_right"),
    );
    assert!(outcome.consumed);
    assert_eq!(
        sets(&outcome),
        vec![(
            ActionTarget::Object(grip),
            "edges".to_owned(),
            json!("bottom_right")
        )]
    );
}

#[test]
fn builtin_material_shaders_are_embedded_and_validated() {
    let source = r#"
        function ui()
            wm.material("sea", {
                vertex = "builtin:sea.vert",
                fragment = "builtin:sea.frag",
                parameters = { "speed", "scale", "foam" },
            })
            wm.material("wake", {
                vertex = "builtin:wake.vert",
                fragment = "builtin:wake.frag",
                parameters = { "prev_x", "prev_y", "cur_x", "cur_y" },
            })
        end
    "#;
    let config = UiConfig::load(source).unwrap();
    assert_eq!(config.materials().len(), 2);
    let material = &config.materials()[0];
    assert_eq!(material.name, "sea");
    assert_eq!(material.parameters, ["speed", "scale", "foam"]);
    assert_eq!(material.vertex_spv.get(..4), Some([3, 2, 35, 7].as_slice()));
    assert_eq!(
        material.fragment_spv.get(..4),
        Some([3, 2, 35, 7].as_slice())
    );
    let wake = &config.materials()[1];
    assert_eq!(wake.name, "wake");
    assert_eq!(wake.vertex_spv.get(..4), Some([3, 2, 35, 7].as_slice()));
    assert_eq!(wake.fragment_spv.get(..4), Some([3, 2, 35, 7].as_slice()));
}

#[test]
fn unknown_builtin_material_fails_at_load() {
    let source = r#"
        function ui()
            wm.material("missing", {
                vertex = "builtin:nope.vert",
                fragment = "builtin:nope.frag",
            })
        end
    "#;
    assert!(UiConfig::load(source).is_err());
}

#[test]
fn touch_handlers_see_the_slot_and_pointer_handlers_are_a_fallback() {
    let source = r##"
        function ui()
            wm.type("pad", {
                attributes = { { name = "tone", kind = "string", default = "idle" } },
                on_touch_down = function(self, event)
                    return { consume = true, effects = { wm.effect.set(self.id, "tone", "touch:" .. event.touch_id) } }
                end,
            })
            wm.type("legacy", {
                attributes = { { name = "tone", kind = "string", default = "idle" } },
                on_pointer_down = function(self, event)
                    return { consume = true, effects = { wm.effect.set(self.id, "tone", "pointer") } }
                end,
            })
            wm.spawn("pad", nil, { name = "pad", rect = { x = 0, y = 0, width = 40, height = 20 } })
            wm.spawn("legacy", nil, { name = "legacy", rect = { x = 50, y = 0, width = 40, height = 20 } })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let names = names(&applied);
    let pad = applied.by_name["pad"];
    let legacy = applied.by_name["legacy"];

    let direct = applied.behavior.dispatch_touch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names,
        EventKind::TouchDown,
        pad,
        5.0,
        5.0,
        7,
    );
    assert!(direct.consumed);
    assert_eq!(
        sets(&direct),
        vec![(
            ActionTarget::Object(pad),
            "tone".to_owned(),
            json!("touch:7")
        )]
    );

    let fallback = applied.behavior.dispatch_touch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names,
        EventKind::TouchDown,
        legacy,
        55.0,
        5.0,
        0,
    );
    assert!(fallback.consumed);
    assert_eq!(
        sets(&fallback),
        vec![(
            ActionTarget::Object(legacy),
            "tone".to_owned(),
            json!("pointer")
        )]
    );
}

#[test]
fn global_on_frame_is_rejected_in_favor_of_object_handlers() {
    let source = r#"
        function ui()
            wm.global({ on_frame = function(self, event) return false end })
        end
    "#;
    assert!(UiConfig::load(source).is_err());
}

#[test]
fn typed_effects_are_parsed_from_handler_outcomes() {
    let source = r##"
        function ui()
            wm.type("probe", {
                attributes = {},
                on_click = function(self)
                    return {
                        consume = true,
                        effects = {
                            wm.effect.set(self.id, "title", "typed"),
                            wm.effect.rect(self.id, { x = 1, y = 2, width = 30, height = 40 }),
                            wm.effect.focus(self.id),
                        },
                    }
                end,
            })
            wm.spawn("probe", nil, {
                name = "p",
                rect = { x = 0, y = 0, width = 10, height = 10 },
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let probe = applied.by_name["p"];
    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names(&applied),
        EventKind::Click,
        probe,
        1.0,
        1.0,
        Some(1),
        None,
    );
    assert_eq!(outcome.effects.len(), 3);
    assert!(matches!(
        &outcome.effects[0],
        EffectIntent::SetAttribute { target: ActionTarget::Object(id), property, value }
            if *id == probe && property == "title" && value == &json!("typed")
    ));
    assert!(matches!(
        &outcome.effects[1],
        EffectIntent::Rect { target: ActionTarget::Object(id), rect }
            if *id == probe && *rect == Rect::new(1.0, 2.0, 30.0, 40.0)
    ));
    assert!(matches!(
        &outcome.effects[2],
        EffectIntent::Focus { target: Some(ActionTarget::Object(id)) } if *id == probe
    ));
}

#[test]
fn presentation_is_parsed_from_handler_outcomes() {
    let source = r##"
        function ui()
            wm.type("probe", {
                attributes = {},
                on_click = function(self)
                    return {
                        present = {
                            opacity = 0.4,
                            x = 3,
                            y = -2,
                            rect = { x = 5, y = 6, width = 20, height = 30 },
                        },
                    }
                end,
            })
            wm.spawn("probe", nil, {
                name = "p",
                rect = { x = 0, y = 0, width = 10, height = 10 },
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let probe = applied.by_name["p"];
    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names(&applied),
        EventKind::Click,
        probe,
        1.0,
        1.0,
        Some(1),
        None,
    );
    let presentation = outcome.presentation.expect("presentation is parsed");
    assert!((presentation.opacity - 0.4).abs() < 0.001);
    assert!((presentation.x - 3.0).abs() < 0.001);
    assert!((presentation.y + 2.0).abs() < 0.001);
    assert_eq!(presentation.rect, Some(Rect::new(5.0, 6.0, 20.0, 30.0)));
}

#[test]
fn presentation_rect_must_have_positive_size() {
    let source = r##"
        function ui()
            wm.type("probe", {
                attributes = {},
                on_click = function(self)
                    return { present = { rect = { x = 0, y = 0, width = 0, height = 10 } } }
                end,
            })
            wm.spawn("probe", nil, {
                name = "p",
                rect = { x = 0, y = 0, width = 10, height = 10 },
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let error = applied
        .behavior
        .dispatch(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            EventKind::Click,
            applied.by_name["p"],
            1.0,
            1.0,
            Some(1),
            None,
        )
        .errors
        .join(" ");
    assert!(error.contains("present.rect"), "{error}");
}

#[test]
fn legacy_handler_fields_are_rejected() {
    let source = r##"
        function ui()
            wm.spawn("panel", nil, {
                name = "panel",
                rect = { x = 0, y = 0, width = 10, height = 10 },
                on_click = function(self, event)
                    return { consume = true, set = { background = "#ff0000" } }
                end,
            })
        end
    "##;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let panel = applied.by_name["panel"];
    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names(&applied),
        EventKind::Click,
        panel,
        5.0,
        5.0,
        None,
        None,
    );
    assert!(
        outcome
            .errors
            .iter()
            .any(|error| error.contains("handler field `set` was removed")),
        "{:?}",
        outcome.errors
    );
    assert!(outcome.effects.is_empty());
}

#[test]
fn pointer_leave_is_parsed_and_dispatched_to_the_previous_object() {
    let source = r#"
        function ui()
            wm.type("probe", {
                attributes = { { name = "state", kind = "string", default = "" } },
                on_pointer_leave = function(self, event)
                    return { effects = { wm.effect.set(self.id, "state", "left") } }
                end,
            })
            wm.spawn("probe", nil, {
                name = "probe",
                rect = { x = 0, y = 0, width = 50, height = 50 },
            })
        end
    "#;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let probe = applied.by_name["probe"];
    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names(&applied),
        EventKind::PointerLeave,
        probe,
        10.0,
        10.0,
        None,
        None,
    );
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert!(matches!(
        &outcome.effects[0],
        EffectIntent::SetAttribute {
            target: ActionTarget::Object(id),
            property,
            value,
        } if *id == probe && property == "state" && value == &json!("left")
    ));
}

#[test]
fn double_click_is_parsed_and_dispatched_to_the_target() {
    let source = r#"
        function ui()
            wm.type("probe", {
                attributes = { { name = "state", kind = "string", default = "" } },
                on_double_click = function(self, event)
                    return { effects = { wm.effect.set(self.id, "state", "double") } }
                end,
            })
            wm.spawn("probe", nil, {
                name = "probe",
                rect = { x = 0, y = 0, width = 50, height = 50 },
            })
        end
    "#;
    let config = UiConfig::load(source).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let probe = applied.by_name["probe"];
    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names(&applied),
        EventKind::DoubleClick,
        probe,
        10.0,
        10.0,
        Some(0x110),
        None,
    );
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert!(matches!(
        &outcome.effects[0],
        EffectIntent::SetAttribute {
            target: ActionTarget::Object(id),
            property,
            value,
        } if *id == probe && property == "state" && value == &json!("double")
    ));
}
