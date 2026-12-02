use std::collections::HashMap;

use ouroboroswm_core::{ObjectId, ObjectTree, Rect};
use ouroboroswm_shell::Shell;
use ouroboroswm_ui::{
    ActionTarget, EffectIntent, EventKind, GestureInput, GestureKind, GesturePhase, UiConfig,
    UiDrawCommand,
};
use serde_json::json;

fn tree_and_shell() -> (ObjectTree, Shell, ObjectId) {
    let mut tree = ObjectTree::new();
    let root = tree
        .create(None, Rect::new(0.0, 0.0, 100.0, 100.0))
        .unwrap();
    (tree, Shell::new().unwrap(), root)
}

fn names(applied: &ouroboroswm_ui::AppliedUi) -> HashMap<ObjectId, String> {
    applied
        .by_name
        .iter()
        .map(|(name, id)| (*id, name.clone()))
        .collect()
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

const COMMAND_SOURCE: &str = r##"
function ui()
    wm.command("true", { "/bin/true" })
    wm.type("runner", {
        attributes = {
            { name = "status", kind = "string", default = "" },
        },
    })
    wm.spawn("runner", nil, {
        name = "good",
        rect = { x = 0, y = 0, width = 10, height = 10 },
        on_click = function(self, event)
            return { consume = true, effects = { wm.effect.set(self.id, "status", tostring(wm.exec("true"))) } }
        end,
    })
    wm.spawn("runner", nil, {
        name = "bad",
        rect = { x = 0, y = 10, width = 10, height = 10 },
        on_click = function(self, event)
            wm.exec("missing")
            return { consume = true }
        end,
    })
end
function layout(ctx) return {} end
"##;

#[test]
fn declared_commands_execute_from_a_handler() {
    let config = UiConfig::load(COMMAND_SOURCE).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let good = applied.by_name["good"];

    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names(&applied),
        EventKind::Click,
        good,
        1.0,
        1.0,
        None,
        None,
    );
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    let status = sets(&outcome)
        .into_iter()
        .find(|(target, property, _)| *target == ActionTarget::Object(good) && property == "status")
        .map(|(_, _, value)| value)
        .expect("handler stored the spawned pid");
    let pid: u32 = status.as_str().unwrap().parse().unwrap();
    assert!(pid > 0);
}

#[test]
fn unknown_command_is_a_non_fatal_handler_error() {
    let config = UiConfig::load(COMMAND_SOURCE).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let bad = applied.by_name["bad"];

    let outcome = applied.behavior.dispatch(
        &tree,
        shell.inspector(),
        Some(&applied.styles),
        &names(&applied),
        EventKind::Click,
        bad,
        1.0,
        1.0,
        None,
        None,
    );
    assert!(
        outcome
            .errors
            .iter()
            .any(|error| error.contains("unknown command `missing`"))
    );
    assert!(
        !sets(&outcome)
            .iter()
            .any(|(_, property, _)| property == "status")
    );
}

#[test]
fn command_declarations_are_validated_at_load_time() {
    for source in [
        r#"function ui() wm.command("x", {}) end"#,
        r#"function ui() wm.command("", { "/bin/true" }) end"#,
        r#"function ui() wm.command("x", { "" }) end"#,
        r#"function ui() wm.command("x", { "  " }) end"#,
        r#"function ui() wm.command("x", { 42 }) end"#,
        r#"function ui() wm.command("x", { "/bin/true" }) wm.command("x", { "/bin/true" }) end"#,
    ] {
        assert!(
            UiConfig::load(source).is_err(),
            "source should fail: {source}"
        );
    }
    assert!(UiConfig::load(r#"function ui() wm.command("true", { "/bin/true" }) end"#).is_ok());
}

fn timer_source(interval: &str, handler: &str, node_interval: &str) -> String {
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
                {node_interval}
            }})
        end
        function layout(ctx) return {{}} end
    "##
    )
}

fn apply_timer_source(
    interval: &str,
    handler: &str,
    node_interval: &str,
) -> (ObjectTree, Shell, ouroboroswm_ui::AppliedUi) {
    let config = UiConfig::load(&timer_source(interval, handler, node_interval)).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    (tree, shell, applied)
}

#[test]
fn on_timer_is_registered_and_uses_the_normal_outcome() {
    let (tree, shell, applied) = apply_timer_source(
        "250",
        r##"function(self, event)
            return { effects = { wm.effect.set(self.id, "phase", (self.attributes.phase or 0) + event.dt_ms) } }
        end"##,
        "",
    );
    let ticker = applied.by_name["ticker"];
    assert!(applied.behavior.has_timer_handlers());
    assert!(applied.behavior.is_timer_target(shell.inspector(), ticker));
    assert_eq!(
        applied
            .behavior
            .timer_interval_ms(shell.inspector(), ticker),
        250
    );

    let outcome = applied
        .behavior
        .dispatch_timer(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            250.0,
        )
        .expect("ticker declares on_timer");
    assert!(!outcome.stop);
    assert!(outcome.errors.is_empty());
    assert_eq!(
        sets(&outcome),
        vec![(
            ActionTarget::Object(ticker),
            "phase".to_owned(),
            json!(250.0)
        )]
    );
}

#[test]
fn per_object_timer_interval_overrides_the_type() {
    let (_, shell, applied) = apply_timer_source(
        "500",
        "function(self, event) return nil end",
        "timer_interval = 20,",
    );
    let ticker = applied.by_name["ticker"];
    assert_eq!(
        applied
            .behavior
            .timer_interval_ms(shell.inspector(), ticker),
        20
    );
}

#[test]
fn timer_nil_continues_while_stop_and_errors_stop_the_object() {
    let (tree, shell, applied) =
        apply_timer_source("200", "function(self, event) return nil end", "");
    let ticker = applied.by_name["ticker"];
    let outcome = applied
        .behavior
        .dispatch_timer(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            200.0,
        )
        .unwrap();
    assert!(!outcome.stop);
    assert!(outcome.errors.is_empty());

    let (tree, shell, applied) = apply_timer_source(
        "200",
        "function(self, event) return { stop = true } end",
        "",
    );
    let ticker = applied.by_name["ticker"];
    let outcome = applied
        .behavior
        .dispatch_timer(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            200.0,
        )
        .unwrap();
    assert!(outcome.stop);

    let (tree, shell, applied) = apply_timer_source(
        "200",
        r#"function(self, event) error("timer boom") end"#,
        "",
    );
    let ticker = applied.by_name["ticker"];
    let outcome = applied
        .behavior
        .dispatch_timer(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            200.0,
        )
        .unwrap();
    assert!(outcome.stop);
    assert!(!outcome.errors.is_empty());
}

#[test]
fn timer_events_carry_local_wall_clock_time() {
    let (tree, shell, applied) = apply_timer_source(
        "1000",
        r#"function(self, event)
            local time = event.time or {}
            return { effects = { wm.effect.set(self.id, "phase", (time.hour or -1) + (time.minute or 0) / 100) } }
        end"#,
        "",
    );
    let ticker = applied.by_name["ticker"];
    let outcome = applied
        .behavior
        .dispatch_timer(
            &tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(&applied),
            ticker,
            1000.0,
        )
        .unwrap();
    assert!(outcome.errors.is_empty());
    let phase = sets(&outcome)[0].2.as_f64().unwrap();
    assert!(
        (0.0..24.0).contains(&phase),
        "local hour/minute out of range: {phase}"
    );
}

#[test]
fn timer_interval_must_be_positive_and_handler_must_be_a_function() {
    for source in [
        r#"function ui() wm.type("x", { timer_interval = 0 }) end"#,
        r#"function ui() wm.type("x", { timer_interval = -5 }) end"#,
        r#"function ui() wm.type("x", { timer_interval = 1.5 }) end"#,
        r#"function ui() wm.type("x", { on_timer = "nope" }) end"#,
        r#"function ui() wm.global({ on_timer = function() end }) end"#,
    ] {
        assert!(
            UiConfig::load(source).is_err(),
            "source should fail: {source}"
        );
    }
}

const DRAW_WINDOWS_SOURCE: &str = r##"
function ui()
    wm.type("probe", {
        draw = function(self, ctx)
            local commands = {}
            for _, window in ipairs(ctx.windows or {}) do
                commands[#commands + 1] = {
                    text = (window.title or "") .. "|" .. (window.app_id or ""),
                    x = 0,
                    y = 0,
                    size = 12,
                    color = "#ffffff",
                }
            end
            for _, window in ipairs(ctx.all_windows or {}) do
                commands[#commands + 1] = {
                    text = "all:" .. (window.title or "") .. "|" .. (window.app_id or ""),
                    x = 0,
                    y = 14,
                    size = 12,
                    color = "#ffffff",
                }
            end
            return commands
        end,
    })
    wm.spawn("probe", nil, {
        name = "probe",
        rect = { x = 0, y = 0, width = 10, height = 10 },
    })
end
function layout(ctx) return {} end
"##;

fn probe_texts(
    applied: &ouroboroswm_ui::AppliedUi,
    tree: &ObjectTree,
    shell: &Shell,
    probe: ObjectId,
) -> Vec<String> {
    applied
        .behavior
        .draw(
            tree,
            shell.inspector(),
            Some(&applied.styles),
            &names(applied),
            probe,
            1920.0,
            1080.0,
        )
        .expect("probe declares draw")
        .expect("draw returns commands")
        .ops()
        .iter()
        .filter_map(|command| match command {
            UiDrawCommand::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn draw_context_sees_visible_windows_with_title_and_app_id() {
    let config = UiConfig::load(DRAW_WINDOWS_SOURCE).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    let probe = applied.by_name["probe"];

    let window = shell
        .spawn_window(&mut tree, Some(root), Rect::new(100.0, 100.0, 200.0, 100.0))
        .unwrap();
    shell
        .inspector_mut()
        .set(window, "title", json!("Kitty"))
        .unwrap();
    shell
        .inspector_mut()
        .set(window, "app_id", json!("kitty"))
        .unwrap();
    tree.set_focus(Some(window)).unwrap();

    assert_eq!(
        probe_texts(&applied, &tree, &shell, probe),
        vec!["Kitty|kitty".to_owned(), "all:Kitty|kitty".to_owned()]
    );

    // `ctx.windows` is draw-visible only, while `ctx.all_windows` keeps the
    // policy snapshot: a taskbar must still be able to restore a minimized
    // window that the scene is not currently drawing.
    tree.set_visible(window, false).unwrap();
    assert_eq!(
        probe_texts(&applied, &tree, &shell, probe),
        vec!["all:Kitty|kitty".to_owned()]
    );
}

const GESTURE_SOURCE: &str = r##"
function ui()
    wm.type("probe", {
        attributes = {
            { name = "gesture", kind = "string", default = "" },
            { name = "phase", kind = "string", default = "" },
            { name = "fingers", kind = "int", default = 0 },
            { name = "dx", kind = "float", default = 0 },
            { name = "dy", kind = "float", default = 0 },
            { name = "scale", kind = "float", default = 1 },
            { name = "rotation", kind = "float", default = 0 },
            { name = "cancelled", kind = "bool", default = false },
        },
    })
    wm.spawn("probe", nil, {
        name = "probe",
        rect = { x = 0, y = 0, width = 10, height = 10 },
    })
    wm.global({
        on_gesture = function(event)
            return {
                consume = event.phase == "begin",
                effects = {
                    wm.effect.set("probe", "gesture", event.gesture),
                    wm.effect.set("probe", "phase", event.phase),
                    wm.effect.set("probe", "fingers", event.fingers),
                    wm.effect.set("probe", "dx", event.dx),
                    wm.effect.set("probe", "dy", event.dy),
                    wm.effect.set("probe", "scale", event.scale),
                    wm.effect.set("probe", "rotation", event.rotation),
                    wm.effect.set("probe", "cancelled", event.cancelled),
                    event.phase == "end" and wm.effect.focus(0) or nil,
                },
            }
        end,
    })
end
function layout(ctx) return {} end
"##;

fn applied_gesture_source() -> (ObjectTree, Shell, ouroboroswm_ui::AppliedUi) {
    let config = UiConfig::load(GESTURE_SOURCE).unwrap();
    let (mut tree, mut shell, root) = tree_and_shell();
    let applied = config.apply(&mut tree, &mut shell, root).unwrap();
    (tree, shell, applied)
}

fn mutation(outcome: &ouroboroswm_ui::BehaviorOutcome, property: &str) -> serde_json::Value {
    sets(outcome)
        .into_iter()
        .find(|(_, name, _)| name == property)
        .map(|(_, _, value)| value)
        .unwrap_or_else(|| panic!("missing mutation `{property}`"))
}

#[test]
fn on_gesture_receives_payload_and_actions() {
    let (tree, shell, applied) = applied_gesture_source();
    let probe = applied.by_name["probe"];

    let begin = GestureInput {
        kind: GestureKind::Pinch,
        phase: GesturePhase::Begin,
        fingers: 3,
        dx: 0.0,
        dy: 0.0,
        scale: 1.0,
        rotation: 0.0,
        cancelled: false,
    };
    let outcome = applied.behavior.dispatch_gesture(
        &tree,
        shell.inspector(),
        &names(&applied),
        probe,
        &begin,
        4.0,
        5.0,
    );
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert!(outcome.consumed);
    assert_eq!(mutation(&outcome, "gesture"), json!("pinch"));
    assert_eq!(mutation(&outcome, "phase"), json!("begin"));
    assert_eq!(mutation(&outcome, "fingers"), json!(3));
    assert_eq!(mutation(&outcome, "scale"), json!(1.0));
    assert_eq!(mutation(&outcome, "cancelled"), json!(false));

    let update = GestureInput {
        kind: GestureKind::Pinch,
        phase: GesturePhase::Update,
        fingers: 3,
        dx: 12.5,
        dy: -4.0,
        scale: 1.75,
        rotation: 22.5,
        cancelled: false,
    };
    let outcome = applied.behavior.dispatch_gesture(
        &tree,
        shell.inspector(),
        &names(&applied),
        probe,
        &update,
        4.0,
        5.0,
    );
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert_eq!(mutation(&outcome, "phase"), json!("update"));
    assert_eq!(mutation(&outcome, "dx"), json!(12.5));
    assert_eq!(mutation(&outcome, "dy"), json!(-4.0));
    assert_eq!(mutation(&outcome, "scale"), json!(1.75));
    assert_eq!(mutation(&outcome, "rotation"), json!(22.5));

    let end = GestureInput {
        kind: GestureKind::Pinch,
        phase: GesturePhase::End,
        fingers: 3,
        dx: 0.0,
        dy: 0.0,
        scale: 1.75,
        rotation: 0.0,
        cancelled: true,
    };
    let outcome = applied.behavior.dispatch_gesture(
        &tree,
        shell.inspector(),
        &names(&applied),
        probe,
        &end,
        4.0,
        5.0,
    );
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert_eq!(mutation(&outcome, "phase"), json!("end"));
    assert_eq!(mutation(&outcome, "cancelled"), json!(true));
    assert!(outcome.effects.iter().any(|effect| matches!(
        effect,
        EffectIntent::Focus {
            target: Some(ActionTarget::Object(id))
        } if id.get() == 0
    )));
}

#[test]
fn on_gesture_is_global_only() {
    for source in [
        r#"function ui() wm.type("probe", { on_gesture = function() return true end }) end"#,
        r#"function ui() wm.spawn("probe", nil, { on_gesture = function() return true end }) end"#,
        r#"function ui() wm.behavior("window", { on_gesture = function() return true end }) end"#,
    ] {
        assert!(
            UiConfig::load(source).is_err(),
            "on_gesture must be rejected outside wm.global: {source}"
        );
    }

    let config = UiConfig::load(
        r#"function ui()
            wm.global({ on_gesture = function(event) return event.phase == "begin" end })
        end
        function layout(ctx) return {} end"#,
    )
    .unwrap();
    assert!(!config.is_empty());
}
