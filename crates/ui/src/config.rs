//! Lua script loading and declaration collection.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use mlua::{Table, Value};
use ouroboroswm_config::ConfigRuntime;
use ouroboroswm_core::{ObjectId, ObjectTree, Rect};
use ouroboroswm_inspect::{AttributeDef, AttributeKind, ObjectType};
use ouroboroswm_shell::{Shell, with_visual_attributes};
use ouroboroswm_style::{Layer, Selector};
use ouroboroswm_ui_ir::{
    ChangeSet, NodeSpec, StableKey, StyleRuleSpec, StyleSheetSpec, TreeSpec, Validator,
};
use serde_json::Value as JsonValue;

use crate::behavior::{
    BehaviorMap, BehaviorNode, BehaviorOverride, CommandTable, EventKind, UiMaterial,
    UiMaterialSpec, has_functions, parse_behavior, spawn_detached,
};
use crate::desktop::AppIndex;
use crate::session::{SessionAction, SessionQueue};
use crate::{BehaviorRuntime, StyleMeta, StyleRuntime, UiError};

/// One object declared by `wm.spawn`.
#[derive(Clone, Debug)]
pub struct UiNode {
    /// Durable declaration key, returned by `wm.spawn`.
    pub key: StableKey,
    pub parent: Option<StableKey>,
    pub type_name: String,
    pub name: Option<String>,
    pub rect: Rect,
    pub z: i32,
    pub visible: bool,
    pub attributes: BTreeMap<String, JsonValue>,
    pub classes: Vec<String>,
    pub states: Vec<String>,
}

/// One rule declared by `wm.style`.
#[derive(Clone, Debug)]
pub struct UiStyleRule {
    pub layer: Layer,
    pub selector: Selector,
    pub declarations: Vec<(String, JsonValue)>,
}

/// One variable declared by `wm.variable`.
#[derive(Clone, Debug)]
pub struct UiVariable {
    pub layer: Option<Layer>,
    pub name: String,
    pub value: JsonValue,
}

/// One PNG image declared by `wm.image`, decoded to RGBA8.
///
/// `pixels` is tightly packed, top row first, four bytes per pixel. The
/// renderer uploads it as `R8G8B8A8_UNORM`; decoding happens once at load time
/// so a broken image is a configuration error, not a per-frame failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiImage {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Paths collected from `wm.image` before assets are resolved.
#[derive(Clone, Debug)]
pub(crate) struct UiImageSpec {
    pub name: String,
    pub path: String,
}

/// Images embedded in the binary and addressable as `builtin:<name>`.
///
/// The wallpaper keeps the shipped `assets/default.lua` self-contained: it can
/// opt in with `wm.image("wallpaper", "builtin:wallpaper")` without shipping
/// an external file next to the config.
const BUILTIN_IMAGES: &[(&str, &[u8])] = &[
    ("wallpaper", include_bytes!("../../../assets/wallpaper.png")),
    (
        "icon-terminal",
        include_bytes!("../../../assets/icons/terminal.png"),
    ),
    (
        "icon-files",
        include_bytes!("../../../assets/icons/files.png"),
    ),
    (
        "icon-browser",
        include_bytes!("../../../assets/icons/browser.png"),
    ),
];

/// Bytes of a built-in image, if `name` is known.
#[must_use]
pub fn builtin_image_bytes(name: &str) -> Option<&'static [u8]> {
    BUILTIN_IMAGES
        .iter()
        .find_map(|(key, bytes)| (*key == name).then_some(*bytes))
}

/// Declarations collected from a configuration source.
#[derive(Debug)]
pub struct UiConfig {
    runtime: ConfigRuntime,
    types: Vec<ObjectType>,
    pub nodes: Vec<UiNode>,
    rules: Vec<UiStyleRule>,
    variables: Vec<UiVariable>,
    type_behaviors: BehaviorMap,
    behaviors: BehaviorMap,
    node_behaviors: HashMap<StableKey, BehaviorOverride>,
    global: BehaviorOverride,
    materials: Vec<UiMaterial>,
    images: Vec<UiImage>,
    commands: CommandTable,
    session: SessionQueue,
}

/// One declaration emitted by the Lua configuration.
///
/// The public `wm.*` functions are sugar over this single internal event
/// stream, so the engine validates and applies every declaration through the
/// same dispatcher.
enum UiEvent {
    Type {
        name: String,
        attributes: Vec<AttributeDef>,
        behavior: BehaviorOverride,
    },
    Spawn {
        node: UiNode,
        behavior: BehaviorOverride,
    },
    Style(UiStyleRule),
    Variable(UiVariable),
    Material(UiMaterialSpec),
    Behavior {
        type_name: String,
        behavior: BehaviorOverride,
    },
    Image(UiImageSpec),
    Command {
        name: String,
        argv: Vec<String>,
    },
    Global(BehaviorOverride),
}

/// Result of applying a [`UiConfig`] to a tree.
#[derive(Debug)]
pub struct AppliedUi {
    /// Created objects in declaration order.
    pub nodes: Vec<ObjectId>,
    /// Objects that declared a `name`, keyed by it.
    pub by_name: HashMap<String, ObjectId>,
    /// Declaration key returned by `wm.spawn` to the object it created.
    pub declarations: HashMap<StableKey, ObjectId>,
    /// Cascade and computed style state for the created objects.
    pub styles: StyleRuntime,
    /// Lua handlers, draw functions and materials.
    pub behavior: BehaviorRuntime,
    /// PNG images declared by `wm.image`, decoded to RGBA8.
    pub images: Vec<UiImage>,
}

#[derive(Default)]
struct UiBuilder {
    types: Vec<ObjectType>,
    type_names: HashSet<String>,
    nodes: Vec<UiNode>,
    node_keys: HashSet<StableKey>,
    names: HashSet<String>,
    rules: Vec<UiStyleRule>,
    variables: Vec<UiVariable>,
    type_behaviors: BehaviorMap,
    behaviors: BehaviorMap,
    node_behaviors: HashMap<StableKey, BehaviorOverride>,
    global: BehaviorOverride,
    materials: Vec<UiMaterialSpec>,
    material_names: HashSet<String>,
    images: Vec<UiImageSpec>,
    image_names: HashSet<String>,
    wants_app_icons: bool,
    commands: CommandTable,
}

impl UiBuilder {
    /// Single mutation point for every Lua declaration.
    fn apply(&mut self, event: UiEvent) -> mlua::Result<()> {
        match event {
            UiEvent::Type {
                name,
                attributes,
                behavior,
            } => {
                if name.trim().is_empty() {
                    return Err(lua_error("type name must not be empty"));
                }
                if !self.type_names.insert(name.clone()) {
                    return Err(lua_error(format!("type `{name}` is declared twice")));
                }
                let mut seen = HashSet::new();
                for definition in &attributes {
                    if !seen.insert(definition.name.clone()) {
                        return Err(lua_error(format!(
                            "type `{name}` declares attribute `{}` twice",
                            definition.name
                        )));
                    }
                }
                self.types.push(with_visual_attributes(ObjectType::new(
                    name.clone(),
                    attributes,
                )));
                if has_functions(&behavior) {
                    self.type_behaviors.insert(name, behavior);
                }
            }
            UiEvent::Spawn { node, behavior } => {
                if let Some(parent) = &node.parent
                    && !self.node_keys.contains(parent)
                {
                    return Err(lua_error(format!(
                        "parent key `{parent}` does not refer to an earlier object"
                    )));
                }
                if !self.node_keys.insert(node.key.clone()) {
                    return Err(lua_error(format!(
                        "declaration key `{}` is declared twice",
                        node.key
                    )));
                }
                if let Some(name) = &node.name
                    && !self.names.insert(name.clone())
                {
                    return Err(lua_error(format!("object name `{name}` is declared twice")));
                }
                if has_functions(&behavior) {
                    self.node_behaviors.insert(node.key.clone(), behavior);
                }
                self.nodes.push(node);
            }
            UiEvent::Style(rule) => self.rules.push(rule),
            UiEvent::Variable(variable) => self.variables.push(variable),
            UiEvent::Material(spec) => {
                if spec.name.trim().is_empty() {
                    return Err(lua_error("material name must not be empty"));
                }
                if !self.material_names.insert(spec.name.clone()) {
                    return Err(lua_error(format!(
                        "material `{}` is declared twice",
                        spec.name
                    )));
                }
                self.materials.push(spec);
            }
            UiEvent::Image(spec) => {
                if spec.name.trim().is_empty() {
                    return Err(lua_error("image name must not be empty"));
                }
                if spec.path.trim().is_empty() {
                    return Err(lua_error("image path must not be empty"));
                }
                if !self.image_names.insert(spec.name.clone()) {
                    return Err(lua_error(format!(
                        "image `{}` is declared twice",
                        spec.name
                    )));
                }
                self.images.push(spec);
            }
            UiEvent::Behavior {
                type_name,
                behavior,
            } => {
                if !has_functions(&behavior) {
                    return Err(lua_error(format!(
                        "behavior `{type_name}` declares no draw or event handlers"
                    )));
                }
                self.behaviors.insert(type_name, behavior);
            }
            UiEvent::Command { name, argv } => {
                if argv.is_empty() {
                    return Err(lua_error("command argv must not be empty"));
                }
                if argv.iter().any(|arg| arg.trim().is_empty()) {
                    return Err(lua_error("command argv entries must not be empty"));
                }
                if self.commands.borrow().contains_key(&name) {
                    return Err(lua_error(format!("command `{name}` is declared twice")));
                }
                self.commands.borrow_mut().insert(name, argv);
            }
            UiEvent::Global(behavior) => {
                if !has_functions(&behavior) {
                    return Err(lua_error(
                        "global behavior declares no draw or event handlers",
                    ));
                }
                if behavior.handlers.contains_key(&EventKind::Frame) {
                    return Err(lua_error(
                        "global behavior cannot declare on_frame; use wm.type/wm.spawn",
                    ));
                }
                if behavior.handlers.contains_key(&EventKind::Timer) {
                    return Err(lua_error(
                        "global behavior cannot declare on_timer; use wm.type/wm.spawn",
                    ));
                }
                if behavior.timer_interval_ms.is_some() {
                    return Err(lua_error(
                        "global behavior cannot declare timer_interval; use wm.type/wm.spawn",
                    ));
                }
                merge_behavior(&mut self.global, behavior);
            }
        }
        Ok(())
    }
}

impl UiConfig {
    /// Executes `source`, installs the `wm` UI API and calls global `ui()`.
    ///
    /// `ui()` is optional. Declarations made at file scope are not supported:
    /// the same source is executed again by the layout engine, which never
    /// calls `ui()`.
    pub fn load(source: &str) -> Result<Self, UiError> {
        Self::load_with_assets(source, None)
    }

    /// Like [`UiConfig::load`], but enables `wm.material` to read `.spv`
    /// files below `asset_root`.
    pub fn load_with_assets(source: &str, asset_root: Option<PathBuf>) -> Result<Self, UiError> {
        let history_path = asset_root.as_ref().map(|root| root.join("launcher.json"));
        let runtime = match asset_root {
            Some(root) => ConfigRuntime::with_asset_root(root)?,
            None => ConfigRuntime::new()?,
        };
        let state = Rc::new(RefCell::new(UiBuilder::default()));
        let commands = state.borrow().commands.clone();
        let session = SessionQueue::default();
        let apps = Rc::new(RefCell::new(AppIndex::new(history_path)));
        install(
            &runtime,
            Rc::clone(&state),
            commands.clone(),
            session.clone(),
            Rc::clone(&apps),
        )?;
        runtime.exec(source)?;

        let ui: Value = runtime.lua().globals().get("ui")?;
        match ui {
            Value::Nil => {}
            Value::Function(_) => {
                runtime.call("ui", ())?;
            }
            _ => return Err(UiError::Invalid("ui must be a function".into())),
        }

        let builder = std::mem::take(&mut *state.borrow_mut());
        let mut materials = Vec::with_capacity(builder.materials.len());
        for spec in &builder.materials {
            materials.push(UiMaterial {
                name: spec.name.clone(),
                vertex_spv: material_bytes(&runtime, &spec.vertex_path)?,
                fragment_spv: material_bytes(&runtime, &spec.fragment_path)?,
                vertex_entry: spec.vertex_entry.clone(),
                fragment_entry: spec.fragment_entry.clone(),
                parameters: spec.parameters.clone(),
            });
        }
        let mut images = Vec::with_capacity(builder.images.len());
        for spec in &builder.images {
            images.push(load_image(&runtime, spec)?);
        }
        if builder.wants_app_icons {
            for (id, icon) in apps.borrow().icon_images() {
                let name = format!("app-icon:{id}");
                if !images.iter().any(|image| image.name == name) {
                    images.push(UiImage {
                        name,
                        width: icon.width,
                        height: icon.height,
                        pixels: icon.pixels,
                    });
                }
            }
        }

        Ok(Self {
            runtime,
            types: builder.types,
            nodes: builder.nodes,
            rules: builder.rules,
            variables: builder.variables,
            type_behaviors: builder.type_behaviors,
            behaviors: builder.behaviors,
            node_behaviors: builder.node_behaviors,
            global: builder.global,
            materials,
            images,
            commands,
            session,
        })
    }

    /// SPIR-V materials declared by `wm.material`, with bytes already read
    /// through the sandboxed asset whitelist.
    #[must_use]
    pub fn materials(&self) -> &[UiMaterial] {
        &self.materials
    }

    /// PNG images declared by `wm.image`, decoded to RGBA8 at load time.
    #[must_use]
    pub fn images(&self) -> &[UiImage] {
        &self.images
    }

    /// Whether the source declared no types, objects, rules, variables,
    /// materials, behavior functions, commands or session actions.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
            && self.nodes.is_empty()
            && self.rules.is_empty()
            && self.variables.is_empty()
            && self.type_behaviors.is_empty()
            && self.behaviors.is_empty()
            && self.node_behaviors.is_empty()
            && self.global.handlers.is_empty()
            && self.global.draw.is_none()
            && self.materials.is_empty()
            && self.images.is_empty()
            && self.commands.borrow().is_empty()
            && self.session.is_empty()
    }

    /// Registers custom types, creates objects and computes their styles.
    ///
    /// All type names and attribute values are validated before the tree is
    /// mutated, so a malformed declaration fails without a half-built UI.
    pub fn apply(
        self,
        tree: &mut ObjectTree,
        shell: &mut Shell,
        root: ObjectId,
    ) -> Result<AppliedUi, UiError> {
        let Self {
            runtime,
            types,
            nodes,
            rules,
            variables,
            mut type_behaviors,
            behaviors,
            mut node_behaviors,
            global,
            materials,
            images,
            commands,
            session,
        } = self;

        for ty in types {
            shell.inspector_mut().register_type(ty)?;
        }

        // `wm.behavior` attaches handlers/draw to an existing type, including
        // built-in shell types such as `window` and `popup`.
        for (type_name, behavior) in behaviors {
            shell.inspector().registry().id_by_name(&type_name)?;
            match type_behaviors.get_mut(&type_name) {
                Some(existing) => merge_behavior(existing, behavior),
                None => {
                    type_behaviors.insert(type_name, behavior);
                }
            }
        }

        validate_declarations(&nodes, &rules, shell.inspector().registry().clone())?;

        let mut by_name = HashMap::new();
        let mut meta = HashMap::new();
        let mut behavior_nodes = HashMap::new();
        let mut declarations = HashMap::new();
        let mut applied_nodes = Vec::with_capacity(nodes.len());

        for node in &nodes {
            let type_id = shell.inspector().registry().id_by_name(&node.type_name)?;
            let parent = match &node.parent {
                Some(key) => {
                    let id = declarations.get(key).copied().ok_or_else(|| {
                        UiError::Invalid(format!(
                            "declaration `{}` references missing parent `{key}`",
                            node.key
                        ))
                    })?;
                    Some(id)
                }
                None => Some(root),
            };
            let id = shell.spawn(tree, type_id, parent, node.rect)?;
            {
                let inspector = shell.inspector_mut();
                for (name, value) in &node.attributes {
                    inspector.set(id, name, value.clone())?;
                }
            }
            tree.set_z(id, node.z)?;
            tree.set_visible(id, node.visible)?;

            applied_nodes.push(id);
            declarations.insert(node.key.clone(), id);
            if let Some(name) = &node.name {
                by_name.insert(name.clone(), id);
            }
            meta.insert(
                id,
                StyleMeta {
                    classes: node.classes.clone(),
                    states: node.states.clone(),
                },
            );
            behavior_nodes.insert(
                id,
                BehaviorNode {
                    type_name: node.type_name.clone(),
                    overrides: node_behaviors.remove(&node.key).unwrap_or_default(),
                },
            );
        }

        let mut styles = StyleRuntime::new(shell.inspector().registry(), &rules, &variables, meta)?;
        styles.compute(tree, shell.inspector_mut())?;

        Ok(AppliedUi {
            nodes: applied_nodes,
            by_name,
            declarations,
            styles,
            behavior: BehaviorRuntime::new(
                runtime,
                type_behaviors,
                behavior_nodes,
                global,
                materials,
                commands,
                session,
            ),
            images,
        })
    }
}

/// Validates the declarative tree and style sheet before any runtime object is
/// created. The declaration key is only an ordering handle inside `UiBuilder`;
/// the IR uses stable names (or `decl:<key>` for unnamed nodes).
fn validate_declarations(
    nodes: &[UiNode],
    rules: &[UiStyleRule],
    registry: ouroboroswm_inspect::TypeRegistry,
) -> Result<(), UiError> {
    let mut tree = TreeSpec::new();
    for node in nodes {
        tree.push(NodeSpec {
            key: node.key.clone(),
            type_name: node.type_name.clone(),
            parent: node.parent.clone(),
            rect: Some(node.rect),
            attributes: node.attributes.clone(),
            classes: node.classes.clone(),
            states: node.states.clone(),
            z: node.z,
            visible: node.visible,
        });
    }

    let mut styles = StyleSheetSpec::new();
    for rule in rules {
        let mut declarations = BTreeMap::new();
        for (name, value) in &rule.declarations {
            declarations.insert(name.clone(), value.clone());
        }
        styles.push(StyleRuleSpec {
            layer: rule.layer,
            selector: rule.selector.clone(),
            declarations,
        });
    }

    Validator::new(registry)?.validate_change_set(ChangeSet {
        tree,
        styles,
        ..ChangeSet::default()
    })?;
    Ok(())
}

fn install(
    runtime: &ConfigRuntime,
    state: Rc<RefCell<UiBuilder>>,
    commands: CommandTable,
    session: SessionQueue,
    apps: Rc<RefCell<AppIndex>>,
) -> Result<(), UiError> {
    let lua = runtime.lua();
    let wm: Table = lua.globals().get("wm")?;

    let type_state = Rc::clone(&state);
    wm.set(
        "type",
        lua.create_function(move |lua, (name, spec): (String, Table)| {
            let mut builder = type_state.borrow_mut();
            define_type(lua, &mut builder, name, spec)
        })?,
    )?;

    let spawn_state = Rc::clone(&state);
    wm.set(
        "spawn",
        lua.create_function(
            move |lua, (type_name, parent, props): (String, Option<String>, Option<Table>)| {
                let mut builder = spawn_state.borrow_mut();
                let parent = parent
                    .map(|parent| {
                        StableKey::new(parent).map_err(|error| lua_error(error.to_string()))
                    })
                    .transpose()?;
                spawn_node(lua, &mut builder, type_name, parent, props)
            },
        )?,
    )?;

    let style_state = Rc::clone(&state);
    wm.set(
        "style",
        lua.create_function(
            move |_, (layer, selector, declarations): (String, String, Table)| {
                let mut builder = style_state.borrow_mut();
                add_style(&mut builder, &layer, &selector, &declarations)
            },
        )?,
    )?;

    let variable_state = Rc::clone(&state);
    wm.set(
        "variable",
        lua.create_function(
            move |_, (layer, name, value): (Option<String>, String, Value)| {
                let mut builder = variable_state.borrow_mut();
                let layer = layer.as_deref().map(parse_layer).transpose()?;
                let value = ConfigRuntime::value_to_json(value)
                    .map_err(|error| lua_error(error.to_string()))?;
                builder.apply(UiEvent::Variable(UiVariable { layer, name, value }))
            },
        )?,
    )?;

    let behavior_state = Rc::clone(&state);
    wm.set(
        "behavior",
        lua.create_function(move |lua, (type_name, spec): (String, Table)| {
            let mut builder = behavior_state.borrow_mut();
            if type_name.trim().is_empty() {
                return Err(lua_error("behavior type name must not be empty"));
            }
            let behavior = parse_behavior(lua, &spec, false)?;
            builder.apply(UiEvent::Behavior {
                type_name,
                behavior,
            })
        })?,
    )?;

    let global_state = Rc::clone(&state);
    wm.set(
        "global",
        lua.create_function(move |lua, spec: Table| {
            let mut builder = global_state.borrow_mut();
            let behavior = parse_behavior(lua, &spec, true)?;
            builder.apply(UiEvent::Global(behavior))
        })?,
    )?;

    let material_state = Rc::clone(&state);
    wm.set(
        "material",
        lua.create_function(move |_, (name, spec): (String, Table)| {
            let mut builder = material_state.borrow_mut();
            if name.trim().is_empty() {
                return Err(lua_error("material name must not be empty"));
            }

            let vertex_path: String = spec.get("vertex")?;
            let fragment_path: String = spec.get("fragment")?;
            if vertex_path.trim().is_empty() || fragment_path.trim().is_empty() {
                return Err(lua_error("material paths must not be empty"));
            }
            let vertex_entry = spec
                .get::<Option<String>>("vertex_entry")?
                .unwrap_or_else(|| "main".to_owned());
            let fragment_entry = spec
                .get::<Option<String>>("fragment_entry")?
                .unwrap_or_else(|| "main".to_owned());
            let mut parameters = Vec::new();
            if let Some(list) = spec.get::<Option<mlua::Table>>("parameters")? {
                for item in list.sequence_values::<String>() {
                    let parameter = item?;
                    if parameter.trim().is_empty() {
                        return Err(lua_error("material parameter names must not be empty"));
                    }
                    if parameters.contains(&parameter) {
                        return Err(lua_error("material parameter names must be unique"));
                    }
                    parameters.push(parameter);
                }
                if parameters.len() > 8 {
                    return Err(lua_error("a material accepts at most eight parameters"));
                }
            }

            builder.apply(UiEvent::Material(UiMaterialSpec {
                name,
                vertex_path,
                fragment_path,
                vertex_entry,
                fragment_entry,
                parameters,
            }))
        })?,
    )?;

    // Typed handler effects. Each helper returns a plain table with a `kind`
    // discriminator; the handler result only accepts these under `effects`.
    let effect = lua.create_table()?;
    effect.set(
        "set",
        lua.create_function(|lua, (id, property, value): (Value, String, Value)| {
            let table = lua.create_table()?;
            table.set("kind", "set")?;
            table.set("id", id)?;
            table.set("property", property)?;
            table.set("value", value)?;
            Ok(table)
        })?,
    )?;
    effect.set(
        "rect",
        lua.create_function(|lua, (id, rect): (Value, Table)| {
            let table = lua.create_table()?;
            table.set("kind", "rect")?;
            table.set("id", id)?;
            table.set("rect", rect)?;
            Ok(table)
        })?,
    )?;
    effect.set(
        "focus",
        lua.create_function(|lua, id: Value| {
            let table = lua.create_table()?;
            table.set("kind", "focus")?;
            table.set("id", id)?;
            Ok(table)
        })?,
    )?;
    for kind in ["raise", "close", "request_frame"] {
        let key = kind.to_owned();
        effect.set(
            key.as_str(),
            lua.create_function(move |lua, id: Value| {
                let table = lua.create_table()?;
                table.set("kind", kind)?;
                table.set("id", id)?;
                Ok(table)
            })?,
        )?;
    }
    effect.set(
        "capture",
        lua.create_function(|lua, (id, capture): (Value, Option<bool>)| {
            let table = lua.create_table()?;
            table.set("kind", "capture")?;
            table.set("id", id)?;
            table.set("capture", capture.unwrap_or(true))?;
            Ok(table)
        })?,
    )?;
    effect.set(
        "window",
        lua.create_function(|lua, (id, options): (Value, Option<Table>)| {
            let table = lua.create_table()?;
            table.set("kind", "window")?;
            table.set("id", id)?;
            if let Some(options) = options {
                for pair in options.pairs::<Value, Value>() {
                    let (key, value) = pair?;
                    table.set(key, value)?;
                }
            }
            Ok(table)
        })?,
    )?;
    wm.set("effect", effect)?;

    // `wm.image` resolves PNG bytes through the same asset whitelist as
    // `wm.material`; `builtin:<name>` names images embedded in the binary so
    // the shipped config does not need external files.
    let image_state = Rc::clone(&state);
    wm.set(
        "image",
        lua.create_function(move |_, (name, path): (String, String)| {
            let mut builder = image_state.borrow_mut();
            builder.apply(UiEvent::Image(UiImageSpec { name, path }))
        })?,
    )?;

    // `wm.command` is the only way to introduce an executable. `wm.exec` can
    // only run a name that was declared here; there is no shell, no string
    // interpolation and no arbitrary argv from a handler.
    let command_state = Rc::clone(&state);
    wm.set(
        "command",
        lua.create_function(move |_, (name, argv): (String, Table)| {
            let mut builder = command_state.borrow_mut();
            if name.trim().is_empty() {
                return Err(lua_error("command name must not be empty"));
            }
            let (name, argv) = parse_command(name, &argv)?;
            builder.apply(UiEvent::Command { name, argv })
        })?,
    )?;

    wm.set(
        "exec",
        lua.create_function(move |_, name: String| {
            let table = commands.borrow();
            let argv = table.get(&name).ok_or_else(|| {
                lua_error(format!(
                    "unknown command `{name}`; declare it with wm.command"
                ))
            })?;
            spawn_detached(argv).map_err(lua_error)
        })?,
    )?;

    // `.desktop` discovery is the rofi-compatible source: the config asks for
    // the installed applications and launches them by id. Entries are scanned
    // lazily on the first `wm.apps()` call; the history sidecar lives next to
    // the config when an asset root is available.
    let apps_list = Rc::clone(&apps);
    let apps_state = Rc::clone(&state);
    wm.set(
        "apps",
        lua.create_function(move |lua, ()| {
            apps_state.borrow_mut().wants_app_icons = true;
            let snapshots = apps_list.borrow().snapshot();
            let table = lua.create_table()?;
            for (index, snapshot) in snapshots.into_iter().enumerate() {
                let app = snapshot.app;
                let item = lua.create_table()?;
                item.set("id", app.id)?;
                item.set("name", app.name)?;
                item.set("comment", app.comment)?;
                if let Some(icon) = app.icon {
                    item.set("icon", icon)?;
                }
                if let Some(icon_image) = snapshot.icon_image {
                    item.set("icon_image", icon_image)?;
                }
                item.set("terminal", app.terminal)?;
                item.set("launch_count", snapshot.launch_count)?;
                item.set("last_launch_age", snapshot.last_launch_age)?;
                let command = lua.create_table()?;
                for (position, argument) in app.exec.iter().enumerate() {
                    command.set(position + 1, argument.clone())?;
                }
                item.set("command", command)?;
                let keywords = lua.create_table()?;
                for (position, keyword) in app.keywords.iter().enumerate() {
                    keywords.set(position + 1, keyword.clone())?;
                }
                item.set("keywords", keywords)?;
                table.set(index + 1, item)?;
            }
            Ok(table)
        })?,
    )?;

    let apps_launch = Rc::clone(&apps);
    wm.set(
        "launch_app",
        lua.create_function(move |_, (id, prefix): (String, Option<Table>)| {
            let app = apps_launch
                .borrow()
                .find(&id)
                .ok_or_else(|| lua_error(format!("unknown application `{id}`")))?;
            let mut prefix_argv = Vec::new();
            if let Some(prefix) = prefix {
                for argument in prefix.sequence_values::<String>() {
                    let argument = argument?;
                    if argument.is_empty() {
                        return Err(lua_error("terminal prefix arguments must not be empty"));
                    }
                    prefix_argv.push(argument);
                }
            }
            let mut argv = Vec::new();
            if app.terminal {
                argv.extend(prefix_argv);
            }
            argv.extend(app.exec);
            let pid = spawn_detached(&argv).map_err(lua_error)?;
            apps_launch.borrow().record(&id);
            Ok(pid)
        })?,
    )?;

    // `wm.session` is an allowlist too: the config names one fixed action and
    // never supplies an argv. Requests are queued and executed by the
    // compositor after the current dispatch, so closing a menu item and
    // powering the machine off are separate steps.
    wm.set(
        "session",
        lua.create_function(move |_, action: String| {
            let parsed = SessionAction::parse(&action).ok_or_else(|| {
                lua_error(format!(
                    "unknown session action `{action}`; expected logout, reboot, poweroff or suspend"
                ))
            })?;
            session.request(parsed);
            Ok(())
        })?,
    )?;

    Ok(())
}

/// Reads and decodes one `wm.image` declaration.
///
/// `builtin:<name>` resolves embedded bytes; every other path goes through the
/// sandboxed asset whitelist rooted at the config directory. Decoding happens
/// here so a broken PNG is a load-time error.
fn load_image(runtime: &ConfigRuntime, spec: &UiImageSpec) -> Result<UiImage, UiError> {
    let bytes = match spec.path.strip_prefix("builtin:") {
        Some(name) => builtin_image_bytes(name)
            .ok_or_else(|| UiError::Invalid(format!("unknown builtin image `{}`", spec.path)))?
            .to_vec(),
        None => runtime.read_asset_bytes(&spec.path)?,
    };
    let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .map_err(|error| UiError::Invalid(format!("image `{}`: {error}", spec.name)))?
        .to_rgba8();
    let (width, height) = decoded.dimensions();
    if width == 0 || height == 0 {
        return Err(UiError::Invalid(format!(
            "image `{}` has zero dimensions",
            spec.name
        )));
    }
    Ok(UiImage {
        name: spec.name.clone(),
        width,
        height,
        pixels: decoded.into_raw(),
    })
}

fn parse_command(name: String, argv: &Table) -> mlua::Result<(String, Vec<String>)> {
    let mut values = Vec::new();
    for item in argv.sequence_values::<Value>() {
        let value = item?;
        let Value::String(text) = value else {
            return Err(lua_error("command argv entries must be strings"));
        };
        let text = text.to_str()?.as_ref().to_owned();
        if text.trim().is_empty() {
            return Err(lua_error("command argv entries must not be empty"));
        }
        values.push(text);
    }
    if values.is_empty() {
        return Err(lua_error(
            "command argv must contain at least the program to run",
        ));
    }
    Ok((name, values))
}

fn define_type(
    lua: &mlua::Lua,
    builder: &mut UiBuilder,
    name: String,
    spec: Table,
) -> mlua::Result<()> {
    let mut attributes = Vec::new();
    if let Some(table) = spec.get::<Option<Table>>("attributes")? {
        for item in table.sequence_values::<Table>() {
            attributes.push(parse_attribute(&item?)?);
        }
    }

    let behavior = parse_behavior(lua, &spec, false)?;
    builder.apply(UiEvent::Type {
        name,
        attributes,
        behavior,
    })
}

fn parse_attribute(item: &Table) -> mlua::Result<AttributeDef> {
    let name: String = item.get("name")?;
    if name.trim().is_empty() {
        return Err(lua_error("attribute name must not be empty"));
    }
    let kind_name: String = item.get("kind")?;
    let kind = match kind_name.as_str() {
        "bool" => AttributeKind::Bool,
        "int" => AttributeKind::Int,
        "float" => AttributeKind::Float,
        "string" => AttributeKind::String,
        "color" => AttributeKind::Color,
        "list" => AttributeKind::List,
        "map" => AttributeKind::Map,
        "structured" => AttributeKind::Structured,
        "asset" => AttributeKind::Asset,
        "enum" => {
            let values: Option<Table> = item.get("values")?;
            let values = values.ok_or_else(|| lua_error("enum attribute requires `values`"))?;
            let values = values
                .sequence_values::<String>()
                .collect::<mlua::Result<Vec<_>>>()?;
            if values.is_empty() {
                return Err(lua_error("enum attribute requires at least one value"));
            }
            AttributeKind::Enum(values)
        }
        other => return Err(lua_error(format!("unknown attribute kind `{other}`"))),
    };

    let default = match item.get::<Option<Value>>("default")? {
        Some(value) => {
            ConfigRuntime::value_to_json(value).map_err(|error| lua_error(error.to_string()))?
        }
        None => default_for(&kind),
    };

    let mut definition = AttributeDef::new(name, kind, default);
    if item.get::<Option<bool>>("read_only")?.unwrap_or(false) {
        definition = definition.read_only();
    }
    if item.get::<Option<bool>>("inheritable")?.unwrap_or(false) {
        definition = definition.inheritable();
    }
    if let Some(description) = item.get::<Option<String>>("description")? {
        definition = definition.description(description);
    }
    definition
        .validate(&definition.default)
        .map_err(|error| lua_error(error.to_string()))?;
    Ok(definition)
}

fn default_for(kind: &AttributeKind) -> JsonValue {
    match kind {
        AttributeKind::Bool => JsonValue::Bool(false),
        AttributeKind::Int => JsonValue::from(0),
        AttributeKind::Float => JsonValue::from(0.0),
        AttributeKind::String | AttributeKind::Asset => JsonValue::from(""),
        AttributeKind::Color => JsonValue::from("#000000"),
        AttributeKind::Enum(values) => JsonValue::from(values.first().cloned().unwrap_or_default()),
        AttributeKind::List | AttributeKind::Structured => JsonValue::Array(Vec::new()),
        AttributeKind::Map => JsonValue::Object(serde_json::Map::new()),
    }
}

fn spawn_node(
    lua: &mlua::Lua,
    builder: &mut UiBuilder,
    type_name: String,
    parent: Option<StableKey>,
    props: Option<Table>,
) -> mlua::Result<String> {
    let props = match props {
        Some(props) => props,
        None => lua.create_table()?,
    };
    let rect_table = props.get::<Option<Table>>("rect")?;
    let source = rect_table.as_ref().unwrap_or(&props);

    let x = number(source, "x")?.unwrap_or(0.0);
    let y = number(source, "y")?.unwrap_or(0.0);
    let width = number(source, "width")?.unwrap_or(0.0);
    let height = number(source, "height")?.unwrap_or(0.0);
    let values = [x, y, width, height];
    if values.iter().any(|value| !value.is_finite()) {
        return Err(lua_error("rect values must be finite"));
    }

    let name = props.get::<Option<String>>("name")?;
    let key = StableKey::new(
        name.clone()
            .unwrap_or_else(|| format!("decl:{}", builder.nodes.len() + 1)),
    )
    .map_err(|error| lua_error(error.to_string()))?;

    let mut attributes = BTreeMap::new();
    if let Some(table) = props.get::<Option<Table>>("attributes")? {
        for pair in table.pairs::<Value, Value>() {
            let (key, value) = pair?;
            let Value::String(key) = key else {
                return Err(lua_error("attribute names must be strings"));
            };
            let key = key.to_str()?.as_ref().to_owned();
            let value = ConfigRuntime::value_to_json(value)
                .map_err(|error| lua_error(error.to_string()))?;
            attributes.insert(key, value);
        }
    }

    let z = match props.get::<Option<i64>>("z")? {
        Some(z) => {
            i32::try_from(z).map_err(|_| lua_error(format!("z value {z} does not fit in i32")))?
        }
        None => 0,
    };
    let visible = props.get::<Option<bool>>("visible")?.unwrap_or(true);

    let behavior = parse_behavior(lua, &props, false)?;
    let node = UiNode {
        key: key.clone(),
        parent,
        type_name,
        name,
        rect: Rect::new(x as f32, y as f32, width as f32, height as f32),
        z,
        visible,
        attributes,
        classes: strings(&props, "classes")?,
        states: strings(&props, "states")?,
    };
    builder.apply(UiEvent::Spawn { node, behavior })?;
    Ok(key.as_str().to_owned())
}

fn add_style(
    builder: &mut UiBuilder,
    layer: &str,
    selector: &str,
    declarations: &Table,
) -> mlua::Result<()> {
    let layer = parse_layer(layer)?;
    let selector = Selector::parse(selector)
        .map_err(|error| lua_error(format!("invalid selector: {error}")))?;

    let mut values = Vec::new();
    for pair in declarations.pairs::<String, Value>() {
        let (property, value) = pair?;
        if property.trim().is_empty() {
            return Err(lua_error("style property must not be empty"));
        }
        let value =
            ConfigRuntime::value_to_json(value).map_err(|error| lua_error(error.to_string()))?;
        values.push((property, value));
    }

    builder.apply(UiEvent::Style(UiStyleRule {
        layer,
        selector,
        declarations: values,
    }))
}

fn parse_layer(layer: &str) -> mlua::Result<Layer> {
    match layer {
        "default" => Ok(Layer::Default),
        "theme" => Ok(Layer::Theme),
        "user" => Ok(Layer::User),
        other => Err(lua_error(format!(
            "unknown style layer `{other}`; expected default, theme or user"
        ))),
    }
}

fn number(table: &Table, name: &str) -> mlua::Result<Option<f64>> {
    table.get::<Option<f64>>(name)
}

fn strings(table: &Table, name: &str) -> mlua::Result<Vec<String>> {
    let Some(values) = table.get::<Option<Table>>(name)? else {
        return Ok(Vec::new());
    };
    values.sequence_values::<String>().collect()
}

fn merge_behavior(base: &mut BehaviorOverride, overlay: BehaviorOverride) {
    if overlay.draw.is_some() {
        base.draw = overlay.draw;
    }
    if overlay.timer_interval_ms.is_some() {
        base.timer_interval_ms = overlay.timer_interval_ms;
    }
    if overlay.frame_interval_ms.is_some() {
        base.frame_interval_ms = overlay.frame_interval_ms;
    }
    for (kind, key) in overlay.handlers {
        base.handlers.insert(kind, key);
    }
}

fn lua_error(message: impl Into<String>) -> mlua::Error {
    mlua::Error::RuntimeError(message.into())
}

/// Reads a `.spv` path through the sandboxed asset whitelist, or resolves a
/// shader embedded in the binary as `builtin:<name>`.
fn material_bytes(runtime: &ConfigRuntime, path: &str) -> Result<Vec<u8>, UiError> {
    if let Some(name) = path.strip_prefix("builtin:") {
        return builtin_material(name).map(<[u8]>::to_vec).ok_or_else(|| {
            UiError::Invalid(format!("unknown builtin material shader `builtin:{name}`"))
        });
    }
    Ok(runtime.read_asset_bytes(path)?)
}

/// Shaders embedded so the default config can use a material without copying
/// external files next to `init.lua`.
fn builtin_material(name: &str) -> Option<&'static [u8]> {
    match name {
        "sea.vert" => Some(include_bytes!("../../../assets/shaders/sea.vert.spv")),
        "sea.frag" => Some(include_bytes!("../../../assets/shaders/sea.frag.spv")),
        _ => None,
    }
}
