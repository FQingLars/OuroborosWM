use std::collections::HashMap;

use ouroboroswm_core::{ObjectId, ObjectTree, Rect};
use ouroboroswm_shell::Shell;
use ouroboroswm_ui::{EventKind, UiConfig, UiDrawCommand};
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
            return { consume = true, set = { status = tostring(wm.exec("true")) } }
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
    let status = outcome
        .mutations
        .iter()
        .find(|(id, property, _)| *id == good && property == "status")
        .map(|(_, _, value)| value.clone())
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
        !outcome
            .mutations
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
            return { set = { phase = (self.attributes.phase or 0) + event.dt_ms } }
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
        outcome.mutations,
        vec![(ticker, "phase".to_owned(), json!(250.0))]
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
            return { set = { phase = (time.hour or -1) + (time.minute or 0) / 100 } }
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
    let phase = outcome.mutations[0].2.as_f64().unwrap();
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
        .into_iter()
        .filter_map(|command| match command {
            UiDrawCommand::Text { text, .. } => Some(text),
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
        vec!["Kitty|kitty".to_owned()]
    );

    // Hidden and minimized windows are excluded from the draw snapshot: a
    // custom chrome list must not advertise a window the scene does not show.
    tree.set_visible(window, false).unwrap();
    assert!(probe_texts(&applied, &tree, &shell, probe).is_empty());
}
