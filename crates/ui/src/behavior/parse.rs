use super::*;

/// Lua snapshot of client windows.
///
/// `event.windows` sees every window together with `visible`; `draw` sees only
/// windows that are currently visible, so custom chrome never lists a hidden
/// or minimized client.
pub(crate) fn windows_table(
    runtime: &ConfigRuntime,
    tree: &ObjectTree,
    inspector: &Inspector,
    names: &HashMap<ObjectId, String>,
    visible_only: bool,
) -> Result<Table, ConfigError> {
    let windows = runtime.lua().create_table()?;
    for id in tree.preorder() {
        let Ok(node) = tree.object(id) else {
            continue;
        };
        let type_name = inspector
            .bound_type(id)
            .ok()
            .and_then(|type_id| inspector.registry().name(type_id).ok());
        if type_name != Some("window") {
            continue;
        }
        if visible_only && !node.visible() {
            continue;
        }
        let entry = runtime.lua().create_table()?;
        entry.set("id", i64::try_from(id.get()).unwrap_or(i64::MAX))?;
        entry.set("type", "window")?;
        entry.set("name", names.get(&id).cloned())?;
        entry.set("z", node.z())?;
        entry.set("visible", node.visible())?;
        entry.set("focused", tree.focused() == Some(id))?;
        if let Ok(value) = inspector.get_computed(id, "title") {
            entry.set("title", json_to_lua(runtime.lua(), &value)?)?;
        }
        if let Ok(value) = inspector.get_computed(id, "app_id") {
            entry.set("app_id", json_to_lua(runtime.lua(), &value)?)?;
        }
        let rect = node.rect();
        let rect_table = runtime.lua().create_table()?;
        rect_table.set("x", rect.x)?;
        rect_table.set("y", rect.y)?;
        rect_table.set("width", rect.width)?;
        rect_table.set("height", rect.height)?;
        entry.set("rect", rect_table)?;
        let attributes = runtime.lua().create_table()?;
        if let Ok(type_id) = inspector.bound_type(id)
            && let Ok(schema) = inspector.registry().schema(type_id)
        {
            for definition in schema {
                if let Ok(value) = inspector.get_computed(id, &definition.name) {
                    attributes.set(
                        definition.name.as_str(),
                        json_to_lua(runtime.lua(), &value)?,
                    )?;
                }
            }
        }
        entry.set("attributes", attributes)?;
        windows.push(entry)?;
    }
    Ok(windows)
}

/// Spawns an allowlisted argv without a shell and without blocking the
/// compositor.
///
/// A short-lived reaper thread calls `wait`, so finished commands do not stay
/// as zombies while long-running applications keep the compositor loop free.
static CHILD_ENVIRONMENT: OnceLock<Mutex<Vec<(String, String)>>> = OnceLock::new();

/// Sets an environment variable inherited by every `wm.exec` child.
///
/// `std::env::set_var` is unsafe in edition 2024 and would also affect the
/// compositor itself; children only need the compositor's Wayland/X11 endpoints.
pub fn set_child_environment(key: &str, value: &str) {
    let mut environment = CHILD_ENVIRONMENT
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, current)) = environment.iter_mut().find(|(name, _)| name == key) {
        *current = value.to_owned();
    } else {
        environment.push((key.to_owned(), value.to_owned()));
    }
}

pub(crate) fn spawn_detached(argv: &[String]) -> Result<u32, String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("command argv must not be empty".to_owned());
    };
    if program.trim().is_empty() {
        return Err("command program must not be empty".to_owned());
    }
    let mut command = Command::new(program);
    command.args(args);
    command.stdin(Stdio::null());
    if let Some(environment) = CHILD_ENVIRONMENT.get() {
        let environment = environment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        command.envs(environment.iter().map(|(key, value)| (key, value)));
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run `{program}`: {error}"))?;
    let pid = child.id();
    let name = program.clone();
    let _ = std::thread::Builder::new()
        .name("ouroboroswm-exec".to_owned())
        .spawn(move || {
            let _ = child.wait();
        })
        .map_err(|error| format!("cannot reap `{name}`: {error}"));
    Ok(pid)
}

#[derive(Default)]
pub(crate) struct HandlerResult {
    pub(super) consumed: bool,
    pub(super) effects: Vec<EffectIntent>,
    pub(super) presentation: Option<Presentation>,
    pub(super) stop: bool,
}

pub(crate) fn parse_handler_result(value: Value) -> Result<HandlerResult, ConfigError> {
    match value {
        Value::Nil | Value::Boolean(false) => Ok(HandlerResult::default()),
        Value::Boolean(true) => Ok(HandlerResult {
            consumed: true,
            ..HandlerResult::default()
        }),
        Value::Table(table) => {
            for pair in table.clone().pairs::<Value, Value>() {
                let (key, _) = pair?;
                if let Value::String(key) = key {
                    let key = key.to_str()?;
                    if matches!(
                        key.as_ref(),
                        "set"
                            | "windows"
                            | "focus"
                            | "raise"
                            | "close"
                            | "capture"
                            | "rect"
                            | "request_frame"
                    ) {
                        return Err(ConfigError::Lua(mlua::Error::runtime(format!(
                            "handler field `{key}` was removed; return typed effects with `effects = {{ wm.effect.* }}`"
                        ))));
                    }
                }
            }
            let mut result = HandlerResult {
                consumed: table.get::<Option<bool>>("consume")?.unwrap_or(false),
                stop: table.get::<Option<bool>>("stop")?.unwrap_or(false),
                ..HandlerResult::default()
            };
            if let Some(effects) = table.get::<Option<Table>>("effects")? {
                result.effects = parse_effects(&effects)?;
            }
            if let Some(present) = table.get::<Option<Table>>("present")? {
                let opacity = present.get::<Option<f64>>("opacity")?.unwrap_or(1.0);
                let x = present.get::<Option<f64>>("x")?.unwrap_or(0.0);
                let y = present.get::<Option<f64>>("y")?.unwrap_or(0.0);
                if !opacity.is_finite() || !x.is_finite() || !y.is_finite() {
                    return Err(ConfigError::Lua(mlua::Error::runtime(
                        "handler `present` values must be finite",
                    )));
                }
                let rect = match present.get::<Option<Table>>("rect")? {
                    Some(rect) => {
                        let rect = rect_from_table(&rect).map_err(|error| {
                            ConfigError::Lua(mlua::Error::runtime(format!(
                                "handler `present.rect` is invalid: {error}"
                            )))
                        })?;
                        if rect.width <= 0.0 || rect.height <= 0.0 {
                            return Err(ConfigError::Lua(mlua::Error::runtime(
                                "handler `present.rect` must have positive width and height",
                            )));
                        }
                        Some(rect)
                    }
                    None => None,
                };
                result.presentation = Some(Presentation {
                    opacity: opacity.clamp(0.0, 1.0) as f32,
                    x: x as f32,
                    y: y as f32,
                    rect,
                });
            }
            Ok(result)
        }
        other => Err(ConfigError::Lua(mlua::Error::runtime(format!(
            "handler must return nil, a boolean or a table, got {}",
            other.type_name()
        )))),
    }
}

pub(super) fn parse_target(value: Value, context: &str) -> Result<ActionTarget, ConfigError> {
    match value {
        Value::Integer(id) => {
            let id = u64::try_from(id).map_err(|_| {
                ConfigError::Lua(mlua::Error::runtime(format!(
                    "{context} `id` must be a non-negative object id"
                )))
            })?;
            Ok(ActionTarget::Object(ObjectId::from_raw(id)))
        }
        Value::String(id) => Ok(ActionTarget::Key(
            StableKey::new(id.to_str()?.as_ref())
                .map_err(|error| ConfigError::Lua(mlua::Error::runtime(error.to_string())))?,
        )),
        other => Err(ConfigError::Lua(mlua::Error::runtime(format!(
            "{context} `id` must be an object id or stable key, got {}",
            other.type_name()
        )))),
    }
}

pub(super) fn parse_window_action(item: &Table) -> Result<WindowAction, ConfigError> {
    let id = parse_target(item.get::<Value>("id")?, "window action")?;
    let rect = match item.get::<Option<Table>>("rect")? {
        Some(rect) => Some(rect_from_table(&rect).map_err(|error| {
            ConfigError::Lua(mlua::Error::runtime(format!(
                "window action `rect` is invalid: {error}"
            )))
        })?),
        None => None,
    };
    let mut set = BTreeMap::new();
    if let Some(values) = item.get::<Option<Table>>("set")? {
        for pair in values.pairs::<String, Value>() {
            let (name, value) = pair?;
            if name.trim().is_empty() {
                return Err(ConfigError::Lua(mlua::Error::runtime(
                    "window action `set` keys must not be empty",
                )));
            }
            set.insert(name, ConfigRuntime::value_to_json(value)?);
        }
    }
    Ok(WindowAction {
        id,
        visible: item.get::<Option<bool>>("visible")?,
        rect,
        set,
        focus: item.get::<Option<bool>>("focus")?.unwrap_or(false),
        raise: item.get::<Option<bool>>("raise")?.unwrap_or(false),
        close: item.get::<Option<bool>>("close")?.unwrap_or(false),
        animate: item.get::<Option<bool>>("animate")?.unwrap_or(false),
    })
}

pub(super) fn parse_effect_intent(item: &Table) -> Result<EffectIntent, ConfigError> {
    let kind: String = item.get("kind")?;
    match kind.as_str() {
        "set" => {
            let target = parse_target(item.get::<Value>("id")?, "effect")?;
            let property: String = item.get("property")?;
            if property.trim().is_empty() {
                return Err(ConfigError::Lua(mlua::Error::runtime(
                    "effect `set` property must not be empty",
                )));
            }
            let value = ConfigRuntime::value_to_json(item.get::<Value>("value")?)?;
            Ok(EffectIntent::SetAttribute {
                target,
                property,
                value,
            })
        }
        "rect" => {
            let target = parse_target(item.get::<Value>("id")?, "effect")?;
            let table: Table = item.get("rect")?;
            let rect = rect_from_table(&table).map_err(|error| {
                ConfigError::Lua(mlua::Error::runtime(format!(
                    "effect `rect` is invalid: {error}"
                )))
            })?;
            Ok(EffectIntent::Rect { target, rect })
        }
        "focus" => {
            let value = item.get::<Value>("id")?;
            let target = match value {
                Value::Nil => None,
                other => Some(parse_target(other, "effect")?),
            };
            Ok(EffectIntent::Focus { target })
        }
        "raise" => Ok(EffectIntent::Raise {
            target: parse_target(item.get::<Value>("id")?, "effect")?,
        }),
        "close" => Ok(EffectIntent::Close {
            target: parse_target(item.get::<Value>("id")?, "effect")?,
        }),
        "request_frame" => Ok(EffectIntent::RequestFrame {
            target: parse_target(item.get::<Value>("id")?, "effect")?,
        }),
        "capture" => Ok(EffectIntent::Capture {
            target: parse_target(item.get::<Value>("id")?, "effect")?,
            capture: item.get::<Option<bool>>("capture")?.unwrap_or(true),
        }),
        "window" => Ok(EffectIntent::Window(parse_window_action(item)?)),
        other => Err(ConfigError::Lua(mlua::Error::runtime(format!(
            "unknown effect kind `{other}`"
        )))),
    }
}

pub(super) fn parse_effects(table: &Table) -> Result<Vec<EffectIntent>, ConfigError> {
    let mut effects = Vec::new();
    for item in table.sequence_values::<Table>() {
        effects.push(parse_effect_intent(&item?)?);
    }
    Ok(effects)
}

pub(crate) fn parse_draw_commands(
    materials: &[UiMaterial],
    value: Value,
) -> Result<Vec<UiDrawCommand>, String> {
    let table = match value {
        Value::Table(table) => table,
        other => {
            return Err(format!(
                "draw must return nil or a table of commands, got {}",
                other.type_name()
            ));
        }
    };

    let mut commands = Vec::new();
    if table
        .contains_key("rect")
        .map_err(|error| error.to_string())?
        || table
            .contains_key("text")
            .map_err(|error| error.to_string())?
        || table
            .contains_key("texture")
            .map_err(|error| error.to_string())?
        || table
            .contains_key("image")
            .map_err(|error| error.to_string())?
    {
        commands.push(parse_draw_command(materials, &table)?);
        return Ok(commands);
    }

    for item in table.sequence_values::<Table>() {
        let item = item.map_err(|error| error.to_string())?;
        commands.push(parse_draw_command(materials, &item)?);
    }
    Ok(commands)
}

pub(super) fn parse_draw_command(
    materials: &[UiMaterial],
    table: &Table,
) -> Result<UiDrawCommand, String> {
    let color = table
        .get::<Option<String>>("color")
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| "#ffffff".to_owned());
    AttributeKind::Color
        .validate(&JsonValue::String(color.clone()))
        .map_err(|error| error.to_string())?;

    let material = table
        .get::<Option<String>>("material")
        .map_err(|error| error.to_string())?;
    if let Some(name) = &material
        && !materials.iter().any(|material| material.name == *name)
    {
        return Err(format!("draw references unknown material `{name}`"));
    }

    let z = table
        .get::<Option<i64>>("z")
        .map_err(|error| error.to_string())?
        .unwrap_or(0);
    let z = i32::try_from(z).map_err(|_| "draw z does not fit in i32".to_owned())?;
    let params = parse_shader_params(table)?;

    if table
        .get::<Option<bool>>("texture")
        .map_err(|error| error.to_string())?
        .unwrap_or(false)
    {
        let rect = match table
            .get::<Option<Table>>("rect")
            .map_err(|error| error.to_string())?
        {
            Some(rect) => rect_from_table(&rect)?,
            None => Rect::new(
                number_or(table, "x", 0.0)? as f32,
                number_or(table, "y", 0.0)? as f32,
                number_or(table, "width", 0.0)? as f32,
                number_or(table, "height", 0.0)? as f32,
            ),
        };
        if !rect.is_finite() || rect.width < 0.0 || rect.height < 0.0 {
            return Err("texture rect must be finite and non-negative".to_owned());
        }
        return Ok(UiDrawCommand::Surface {
            rect,
            tint: color,
            z,
        });
    }

    if let Some(name) = table
        .get::<Option<String>>("image")
        .map_err(|error| error.to_string())?
    {
        if name.trim().is_empty() {
            return Err("draw image name must not be empty".to_owned());
        }
        let rect = match table
            .get::<Option<Table>>("rect")
            .map_err(|error| error.to_string())?
        {
            Some(rect) => rect_from_table(&rect)?,
            None => Rect::new(
                number_or(table, "x", 0.0)? as f32,
                number_or(table, "y", 0.0)? as f32,
                number_or(table, "width", 0.0)? as f32,
                number_or(table, "height", 0.0)? as f32,
            ),
        };
        if !rect.is_finite() || rect.width <= 0.0 || rect.height <= 0.0 {
            return Err("draw image rect must be finite and positive".to_owned());
        }
        let tint = table
            .get::<Option<String>>("tint")
            .map_err(|error| error.to_string())?
            .unwrap_or(color);
        AttributeKind::Color
            .validate(&JsonValue::String(tint.clone()))
            .map_err(|error| error.to_string())?;
        return Ok(UiDrawCommand::Image {
            name,
            rect,
            tint,
            z,
        });
    }

    if let Some(text) = table
        .get::<Option<String>>("text")
        .map_err(|error| error.to_string())?
    {
        let x = number_or(table, "x", 0.0)?;
        let y = number_or(table, "y", 0.0)?;
        let size = number_or(table, "size", 14.0)?;
        if !size.is_finite() || size <= 0.0 {
            return Err("text size must be a positive finite number".to_owned());
        }
        return Ok(UiDrawCommand::Text {
            origin: Point::new(x as f32, y as f32),
            text,
            size: size as f32,
            color,
            material,
            z,
        });
    }

    let rect = match table
        .get::<Option<Table>>("rect")
        .map_err(|error| error.to_string())?
    {
        Some(rect) => rect_from_table(&rect)?,
        None => Rect::new(
            number_or(table, "x", 0.0)? as f32,
            number_or(table, "y", 0.0)? as f32,
            number_or(table, "width", 0.0)? as f32,
            number_or(table, "height", 0.0)? as f32,
        ),
    };

    Ok(UiDrawCommand::Rect {
        rect,
        color,
        material,
        params,
        z,
    })
}

pub(super) fn parse_shader_params(table: &Table) -> Result<Option<[f32; 8]>, String> {
    let Some(values) = table
        .get::<Option<Table>>("params")
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let mut params = [0.0f32; 8];
    for (index, value) in values.sequence_values::<f64>().enumerate() {
        let value = value.map_err(|error| error.to_string())?;
        if !value.is_finite() {
            return Err("draw params must be finite".to_owned());
        }
        if index >= params.len() {
            return Err("draw params accepts at most eight values".to_owned());
        }
        params[index] = value as f32;
    }
    Ok(Some(params))
}

pub(super) fn rect_from_table(table: &Table) -> Result<Rect, String> {
    let rect = Rect::new(
        number_or(table, "x", 0.0)? as f32,
        number_or(table, "y", 0.0)? as f32,
        number_or(table, "width", 0.0)? as f32,
        number_or(table, "height", 0.0)? as f32,
    );
    if !rect.is_finite() {
        return Err("draw rect must be finite".to_owned());
    }
    Ok(rect)
}

pub(super) fn number_or(table: &Table, name: &str, default: f64) -> Result<f64, String> {
    let value = table
        .get::<Option<f64>>(name)
        .map_err(|error| error.to_string())?
        .unwrap_or(default);
    if !value.is_finite() {
        return Err(format!("draw `{name}` must be finite"));
    }
    Ok(value)
}

/// Reads behavior functions from a `wm.type`/`wm.spawn` table.
///
/// `allow_gesture` is true only for `wm.global`: `on_gesture` is window-manager
/// policy, so a type or object declaration is a load-time error rather than a
/// silently ignored handler.
pub(crate) fn parse_behavior(
    lua: &mlua::Lua,
    table: &Table,
    allow_gesture: bool,
) -> mlua::Result<BehaviorOverride> {
    let mut behavior = BehaviorOverride::default();
    if let Some(function) = table.get::<Option<Function>>("draw")? {
        behavior.draw = Some(lua.create_registry_value(function)?);
    }
    if let Some(interval) = table.get::<Option<i64>>("timer_interval")? {
        let interval = u64::try_from(interval)
            .ok()
            .filter(|interval| *interval > 0);
        behavior.timer_interval_ms = Some(interval.ok_or_else(|| {
            mlua::Error::runtime("timer_interval must be a positive integer (milliseconds)")
        })?);
    }
    if let Some(interval) = table.get::<Option<i64>>("frame_interval")? {
        let interval = u64::try_from(interval)
            .ok()
            .filter(|interval| *interval > 0);
        behavior.frame_interval_ms = Some(interval.ok_or_else(|| {
            mlua::Error::runtime("frame_interval must be a positive integer (milliseconds)")
        })?);
    }
    for kind in [
        EventKind::Click,
        EventKind::DoubleClick,
        EventKind::PointerDown,
        EventKind::PointerUp,
        EventKind::PointerMove,
        EventKind::PointerLeave,
        EventKind::TouchDown,
        EventKind::TouchMove,
        EventKind::TouchUp,
        EventKind::TouchCancel,
        EventKind::KeyDown,
        EventKind::KeyUp,
        EventKind::WindowOpen,
        EventKind::WindowRestore,
        EventKind::WindowMoveRequest,
        EventKind::WindowResizeRequest,
        EventKind::WindowMinimizeRequest,
        EventKind::WindowCloseRequest,
        EventKind::Focus,
        EventKind::Frame,
        EventKind::Timer,
    ] {
        if let Some(function) = table.get::<Option<Function>>(kind.declaration_key())? {
            behavior
                .handlers
                .insert(kind, lua.create_registry_value(function)?);
        }
    }
    if let Some(function) = table.get::<Option<Function>>("on_gesture")? {
        if !allow_gesture {
            return Err(mlua::Error::runtime(
                "on_gesture is global-only; declare it with wm.global",
            ));
        }
        behavior
            .handlers
            .insert(EventKind::Gesture, lua.create_registry_value(function)?);
    }
    Ok(behavior)
}

/// Whether a behavior declares at least one function or a timer interval.
#[must_use]
pub fn has_functions(behavior: &BehaviorOverride) -> bool {
    behavior.draw.is_some() || !behavior.handlers.is_empty() || behavior.timer_interval_ms.is_some()
}

/// Converts JSON attribute data back into a Lua table for `self.attributes`.
pub(crate) fn json_to_lua(lua: &mlua::Lua, value: &JsonValue) -> Result<Value, ConfigError> {
    Ok(match value {
        JsonValue::Null => Value::Nil,
        JsonValue::Bool(value) => Value::Boolean(*value),
        JsonValue::Number(value) => {
            if let Some(integer) = value.as_i64() {
                Value::Integer(integer)
            } else if let Some(number) = value.as_f64() {
                Value::Number(number)
            } else {
                return Err(ConfigError::NonFiniteNumber);
            }
        }
        JsonValue::String(value) => Value::String(lua.create_string(value)?),
        JsonValue::Array(values) => {
            let table = lua.create_table_with_capacity(values.len(), 0)?;
            for (index, value) in values.iter().enumerate() {
                table.set(index + 1, json_to_lua(lua, value)?)?;
            }
            Value::Table(table)
        }
        JsonValue::Object(values) => {
            let table = lua.create_table_with_capacity(0, values.len())?;
            for (name, value) in values {
                table.set(name.as_str(), json_to_lua(lua, value)?)?;
            }
            Value::Table(table)
        }
    })
}

pub(crate) type BehaviorMap = HashMap<String, BehaviorOverride>;
