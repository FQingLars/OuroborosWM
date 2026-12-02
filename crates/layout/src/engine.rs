use mlua::{Lua, Table, Value};
use ouroboroswm_config::ConfigRuntime;
use ouroboroswm_core::{ObjectId, Rect};

use crate::{LayoutAssignment, LayoutError, LayoutObject, LayoutScene};

/// Name of the global Lua entry point invoked by [`LayoutEngine`].
pub const ENTRY_POINT: &str = "layout";

/// Guard against pathological attribute values copied into Lua.
const MAX_ATTRIBUTE_DEPTH: usize = 64;

/// Runs a `layout(ctx)` function from the active Lua configuration.
///
/// The engine owns a sandboxed [`ConfigRuntime`]. Each call resets the
/// instruction budget, builds a fresh `ctx` table from the supplied
/// [`LayoutScene`] and returns the rectangles described by the Lua result.
/// Nothing is written to the tree here: the workspace turns these assignments
/// into a validated `ui-ir` geometry batch.
#[derive(Debug)]
pub struct LayoutEngine {
    runtime: ConfigRuntime,
}

impl LayoutEngine {
    /// Compiles `source` in a fresh sandbox and requires a global `layout`
    /// function.
    ///
    /// The whole configuration file is executed, so the layout function can
    /// read the same `config` table as the rest of the configuration.
    pub fn new(source: &str) -> Result<Self, LayoutError> {
        let runtime = ConfigRuntime::new()?;
        runtime.exec(source)?;
        if runtime
            .lua()
            .globals()
            .get::<mlua::Function>(ENTRY_POINT)
            .is_err()
        {
            return Err(LayoutError::MissingEntryPoint);
        }
        Ok(Self { runtime })
    }

    /// Runs one layout pass and returns the requested rectangles.
    ///
    /// A Lua runtime error, an exhausted instruction budget or a malformed
    /// return value produces an error and no assignments; the tree is never
    /// partially touched by this method because it does not touch the tree at
    /// all.
    pub fn layout(&self, scene: &LayoutScene) -> Result<Vec<LayoutAssignment>, LayoutError> {
        let context = scene_to_lua(self.runtime.lua(), scene)?;
        let result = self.runtime.call(ENTRY_POINT, context)?;
        assignments_from_lua(result)
    }

    /// Drains messages written by the layout code through `wm.log`.
    pub fn take_logs(&self) -> Vec<String> {
        self.runtime.take_logs()
    }
}

fn scene_to_lua(lua: &Lua, scene: &LayoutScene) -> mlua::Result<Table> {
    let context = lua.create_table()?;
    context.set("width", scene.width)?;
    context.set("height", scene.height)?;

    let objects = lua.create_table()?;
    let by_id = lua.create_table()?;
    for (index, object) in scene.objects.iter().enumerate() {
        let view = object_to_lua(lua, object)?;
        by_id.set(object.id.get(), view.clone())?;
        objects.set(index + 1, view)?;
    }
    context.set("objects", objects)?;
    context.set("by_id", by_id)?;
    Ok(context)
}

fn object_to_lua(lua: &Lua, object: &LayoutObject) -> mlua::Result<Table> {
    let view = lua.create_table()?;
    view.set("id", object.id.get())?;
    if let Some(parent) = object.parent {
        view.set("parent", parent.get())?;
    }
    view.set("type", object.type_name.as_str())?;

    let rect = lua.create_table()?;
    rect.set("x", object.rect.x)?;
    rect.set("y", object.rect.y)?;
    rect.set("width", object.rect.width)?;
    rect.set("height", object.rect.height)?;
    view.set("rect", rect)?;

    view.set("z", object.z)?;
    view.set("visible", object.visible)?;

    let children = lua.create_table()?;
    for (index, child) in object.children.iter().enumerate() {
        children.set(index + 1, child.get())?;
    }
    view.set("children", children)?;

    let attributes = lua.create_table()?;
    for (name, value) in &object.attributes {
        attributes.set(name.as_str(), json_to_lua(lua, value, 0)?)?;
    }
    view.set("attributes", attributes)?;
    Ok(view)
}

fn json_to_lua(lua: &Lua, value: &serde_json::Value, depth: usize) -> mlua::Result<Value> {
    if depth > MAX_ATTRIBUTE_DEPTH {
        return Err(mlua::Error::runtime(
            "attribute value nesting exceeds the layout bridge limit",
        ));
    }
    Ok(match value {
        serde_json::Value::Null => Value::Nil,
        serde_json::Value::Bool(inner) => Value::Boolean(*inner),
        serde_json::Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Value::Integer(integer)
            } else if let Some(float) = number.as_f64() {
                Value::Number(float)
            } else {
                return Err(mlua::Error::runtime(
                    "attribute number is not representable",
                ));
            }
        }
        serde_json::Value::String(text) => Value::String(lua.create_string(text)?),
        serde_json::Value::Array(items) => {
            let table = lua.create_table()?;
            for (index, item) in items.iter().enumerate() {
                table.set(index + 1, json_to_lua(lua, item, depth + 1)?)?;
            }
            Value::Table(table)
        }
        serde_json::Value::Object(map) => {
            let table = lua.create_table()?;
            for (key, item) in map {
                table.set(key.as_str(), json_to_lua(lua, item, depth + 1)?)?;
            }
            Value::Table(table)
        }
    })
}

fn assignments_from_lua(value: Value) -> Result<Vec<LayoutAssignment>, LayoutError> {
    match value {
        Value::Nil => Ok(Vec::new()),
        Value::Table(table) => assignments_from_table(&table),
        other => Err(LayoutError::InvalidResult(format!(
            "expected nil or an array of rectangles, got {}",
            other.type_name()
        ))),
    }
}

fn assignments_from_table(table: &Table) -> Result<Vec<LayoutAssignment>, LayoutError> {
    if table.raw_len() == 0 {
        // Distinguish an empty array from a map: a map is a common mistake and
        // silently ignoring it would look like layout simply did nothing.
        if let Some(pair) = table.clone().pairs::<Value, Value>().next() {
            pair?;
            return Err(LayoutError::InvalidResult(
                "expected an array of rectangles, got a table with non-array keys".to_owned(),
            ));
        }
        return Ok(Vec::new());
    }

    let mut assignments = Vec::with_capacity(table.raw_len());
    for (index, entry) in table.sequence_values::<Value>().enumerate() {
        let index = index + 1;
        let entry = entry?;
        let Value::Table(entry) = entry else {
            return Err(LayoutError::InvalidResult(format!(
                "assignment {index} must be a table, got {}",
                entry.type_name()
            )));
        };
        assignments.push(LayoutAssignment {
            id: id_field(&entry, index)?,
            rect: Rect::new(
                number_field(&entry, "x", index)?,
                number_field(&entry, "y", index)?,
                number_field(&entry, "width", index)?,
                number_field(&entry, "height", index)?,
            ),
        });
    }
    Ok(assignments)
}

fn id_field(table: &Table, index: usize) -> Result<ObjectId, LayoutError> {
    match table.get::<Value>("id")? {
        Value::Integer(id) if id >= 0 => Ok(ObjectId::from_raw(id as u64)),
        Value::Number(id) if id >= 0.0 && id.fract() == 0.0 && id <= u64::MAX as f64 => {
            Ok(ObjectId::from_raw(id as u64))
        }
        other => Err(LayoutError::InvalidResult(format!(
            "assignment {index}: `id` must be a non-negative integer, got {}",
            other.type_name()
        ))),
    }
}

fn number_field(table: &Table, field: &str, index: usize) -> Result<f32, LayoutError> {
    match table.get::<Value>(field)? {
        // Geometry is deliberately not validated: finite, negative and
        // out-of-screen values are layout policy, not a bridge concern.
        Value::Integer(value) => Ok(value as f32),
        Value::Number(value) => Ok(value as f32),
        other => Err(LayoutError::InvalidResult(format!(
            "assignment {index}: `{field}` must be a number, got {}",
            other.type_name()
        ))),
    }
}
