//! Sandboxed Lua configuration runtime.
//!
//! The runtime owns a single `mlua::Lua` state, restricts the standard library
//! to data-only modules, enforces an instruction budget and exposes only the
//! compositor API. Configuration reloads build a fresh runtime and swap it in
//! only after the new script executes successfully.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState};
use serde_json::{Map, Number};
use thiserror::Error;

const DEFAULT_INSTRUCTION_BUDGET: u64 = 1_000_000;
const HOOK_INTERVAL: u64 = 1_000;
const MAX_VALUE_DEPTH: usize = 64;

/// Errors produced by the configuration runtime.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Lua error: {0}")]
    Lua(#[from] mlua::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("asset path must be relative and contain no '..' components")]
    InvalidAssetPath,
    #[error("asset path escapes the configured asset root")]
    AssetOutsideRoot,
    #[error("asset access is not configured for this runtime")]
    AssetsDisabled,
    #[error("Lua value cannot be represented as configuration data")]
    UnsupportedLuaValue,
    #[error("non-finite number in configuration result")]
    NonFiniteNumber,
    #[error("table key is not a string")]
    NonStringTableKey,
    #[error("configuration value nesting exceeds {MAX_VALUE_DEPTH} levels")]
    ValueTooDeep,
    #[error("Lua instruction budget exhausted")]
    InstructionBudgetExceeded,
}

/// A sandboxed Lua state.
/// Version of the Lua-facing `wm` API. Bump on breaking API changes.
pub const LUA_API_VERSION: u32 = 1;

pub struct ConfigRuntime {
    lua: Lua,
    budget: Arc<AtomicI64>,
    logs: Arc<Mutex<Vec<String>>>,
    instruction_budget: u64,
    asset_root: Option<PathBuf>,
}

impl fmt::Debug for ConfigRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigRuntime")
            .field("instruction_budget", &self.instruction_budget)
            .finish_non_exhaustive()
    }
}

impl ConfigRuntime {
    /// Creates a runtime without filesystem asset access.
    pub fn new() -> Result<Self, ConfigError> {
        Self::with_options(None, DEFAULT_INSTRUCTION_BUDGET)
    }

    /// Creates a runtime that can read assets below `root`.
    pub fn with_asset_root(root: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        Self::with_options(Some(root.into()), DEFAULT_INSTRUCTION_BUDGET)
    }

    /// Creates a runtime with a custom instruction budget.
    pub fn with_budget(instruction_budget: u64) -> Result<Self, ConfigError> {
        Self::with_options(None, instruction_budget)
    }

    fn with_options(
        asset_root: Option<PathBuf>,
        instruction_budget: u64,
    ) -> Result<Self, ConfigError> {
        let asset_root = asset_root.map(std::fs::canonicalize).transpose()?;

        // `ALL_SAFE` includes IO/OS/PACKAGE; those are process and filesystem
        // escape hatches, so keep only data/coroutine libraries.
        let libraries = StdLib::ALL_SAFE & !StdLib::OS & !StdLib::IO & !StdLib::PACKAGE;
        let lua = Lua::new_with(libraries, LuaOptions::default())?;

        let globals = lua.globals();
        for name in ["dofile", "loadfile", "require", "package", "debug"] {
            globals.set(name, Value::Nil)?;
        }

        let budget = Arc::new(AtomicI64::new(
            i64::try_from(instruction_budget).unwrap_or(i64::MAX),
        ));
        let hook_budget = Arc::clone(&budget);
        lua.set_hook(
            HookTriggers::new()
                .every_nth_instruction(u32::try_from(HOOK_INTERVAL).unwrap_or(u32::MAX)),
            move |_lua, _debug| {
                if hook_budget.fetch_sub(
                    i64::try_from(HOOK_INTERVAL).unwrap_or(i64::MAX),
                    Ordering::Relaxed,
                ) <= 0
                {
                    Err(mlua::Error::runtime("instruction budget exhausted"))
                } else {
                    Ok(VmState::Continue)
                }
            },
        )?;

        let logs = Arc::new(Mutex::new(Vec::new()));
        let wm = lua.create_table()?;
        wm.set("version", env!("CARGO_PKG_VERSION"))?;
        wm.set("api_version", LUA_API_VERSION)?;

        let logs_for_log = Arc::clone(&logs);
        wm.set(
            "log",
            lua.create_function(move |_, message: String| {
                logs_for_log
                    .lock()
                    .expect("log mutex poisoned")
                    .push(message);
                Ok(())
            })?,
        )?;

        if let Some(root) = asset_root.clone() {
            wm.set(
                "read_asset",
                lua.create_function(move |_, path: String| {
                    read_asset(&root, &path)
                        .map_err(|error| mlua::Error::runtime(error.to_string()))
                })?,
            )?;
        }

        globals.set("wm", wm)?;

        Ok(Self {
            lua,
            budget,
            logs,
            instruction_budget,
            asset_root,
        })
    }

    /// Executes a chunk and discards its result.
    pub fn exec(&self, source: &str) -> Result<(), ConfigError> {
        self.reset_budget();
        let result = self.lua.load(source).exec();
        self.finish_execution(result)
    }

    /// Executes a chunk and converts its result to JSON-compatible data.
    pub fn eval(&self, source: &str) -> Result<serde_json::Value, ConfigError> {
        self.reset_budget();
        let result: mlua::Result<Value> = self.lua.load(source).eval();
        self.finish_execution(result)
            .and_then(|value| lua_to_json(value, 0))
    }

    /// Calls a global Lua function with `args`, resetting the instruction
    /// budget for this call.
    ///
    /// Lua errors (including budget exhaustion) are returned as
    /// [`ConfigError`]; they never unwind into the caller.
    pub fn call(
        &self,
        function: &str,
        args: impl mlua::IntoLuaMulti,
    ) -> Result<Value, ConfigError> {
        self.reset_budget();
        let function: mlua::Function = self.lua.globals().get(function)?;
        let result = function.call::<Value>(args);
        self.finish_execution(result)
    }

    /// Calls an already captured Lua function, resetting the instruction
    /// budget for this call.
    ///
    /// Needed when callbacks are stored by registry key and invoked later.
    pub fn invoke(
        &self,
        function: &mlua::Function,
        args: impl mlua::IntoLuaMulti,
    ) -> Result<Value, ConfigError> {
        self.reset_budget();
        let result = function.call::<Value>(args);
        self.finish_execution(result)
    }

    /// Reads an asset below the configured root as raw bytes.
    ///
    /// Uses the same whitelist rules as [`ConfigRuntime::read_asset`], which
    /// makes it safe to load precompiled `.spv` files from Lua declarations.
    pub fn read_asset_bytes(&self, path: &str) -> Result<Vec<u8>, ConfigError> {
        let root = self
            .asset_root
            .as_deref()
            .ok_or(ConfigError::AssetsDisabled)?;
        read_asset_bytes(root, path)
    }

    /// Converts a Lua value into JSON-compatible configuration data.
    ///
    /// This is the same conversion used by [`ConfigRuntime::eval`]; integration
    /// code needs it when a Lua callback hands values back directly.
    pub fn value_to_json(value: Value) -> Result<serde_json::Value, ConfigError> {
        lua_to_json(value, 0)
    }

    /// Access to the underlying Lua state for integration code.
    ///
    /// Callers are responsible for keeping the sandbox invariants intact.
    #[must_use]
    pub fn lua(&self) -> &Lua {
        &self.lua
    }

    /// Drains messages written through `wm.log`.
    pub fn take_logs(&self) -> Vec<String> {
        std::mem::take(&mut *self.logs.lock().expect("log mutex poisoned"))
    }

    fn reset_budget(&self) {
        self.budget.store(
            i64::try_from(self.instruction_budget).unwrap_or(i64::MAX),
            Ordering::Relaxed,
        );
    }

    fn finish_execution<T>(&self, result: mlua::Result<T>) -> Result<T, ConfigError> {
        if self.budget.load(Ordering::Relaxed) <= 0 {
            return Err(ConfigError::InstructionBudgetExceeded);
        }
        Ok(result?)
    }
}

/// A configuration that can be reloaded atomically.
pub struct ReloadableConfig {
    asset_root: Option<PathBuf>,
    instruction_budget: u64,
    current: ConfigRuntime,
}

impl fmt::Debug for ReloadableConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReloadableConfig")
            .field("asset_root", &self.asset_root)
            .field("instruction_budget", &self.instruction_budget)
            .finish_non_exhaustive()
    }
}

impl ReloadableConfig {
    pub fn new() -> Result<Self, ConfigError> {
        Self::with_options(None, DEFAULT_INSTRUCTION_BUDGET)
    }

    pub fn with_asset_root(root: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        Self::with_options(Some(root.into()), DEFAULT_INSTRUCTION_BUDGET)
    }

    pub fn with_budget(instruction_budget: u64) -> Result<Self, ConfigError> {
        Self::with_options(None, instruction_budget)
    }

    fn with_options(
        asset_root: Option<PathBuf>,
        instruction_budget: u64,
    ) -> Result<Self, ConfigError> {
        let current = ConfigRuntime::with_options(asset_root.clone(), instruction_budget)?;
        Ok(Self {
            asset_root,
            instruction_budget,
            current,
        })
    }

    /// Builds a fresh runtime, executes `source`, and swaps only on success.
    ///
    /// On failure the previous runtime remains active (last-known-good config).
    pub fn load(&mut self, source: &str) -> Result<(), ConfigError> {
        let candidate =
            ConfigRuntime::with_options(self.asset_root.clone(), self.instruction_budget)?;
        candidate.exec(source)?;
        self.current = candidate;
        Ok(())
    }

    #[must_use]
    pub fn current(&self) -> &ConfigRuntime {
        &self.current
    }

    #[must_use]
    pub fn into_current(self) -> ConfigRuntime {
        self.current
    }
}

fn asset_path(root: &Path, relative: &str) -> Result<PathBuf, ConfigError> {
    let path = Path::new(relative);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(ConfigError::InvalidAssetPath);
    }

    let canonical = root.join(path).canonicalize()?;
    if !canonical.starts_with(root) {
        return Err(ConfigError::AssetOutsideRoot);
    }
    Ok(canonical)
}

fn read_asset(root: &Path, relative: &str) -> Result<String, ConfigError> {
    Ok(std::fs::read_to_string(asset_path(root, relative)?)?)
}

fn read_asset_bytes(root: &Path, relative: &str) -> Result<Vec<u8>, ConfigError> {
    Ok(std::fs::read(asset_path(root, relative)?)?)
}

fn lua_to_json(value: Value, depth: usize) -> Result<serde_json::Value, ConfigError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(ConfigError::ValueTooDeep);
    }

    match value {
        Value::Nil => Ok(serde_json::Value::Null),
        Value::Boolean(value) => Ok(serde_json::Value::Bool(value)),
        Value::Integer(value) => Ok(serde_json::Value::Number(Number::from(value))),
        Value::Number(value) => Number::from_f64(value)
            .map(serde_json::Value::Number)
            .ok_or(ConfigError::NonFiniteNumber),
        Value::String(value) => Ok(serde_json::Value::String(
            value.to_str()?.as_ref().to_owned(),
        )),
        Value::Table(table) => table_to_json(&table, depth + 1),
        _ => Err(ConfigError::UnsupportedLuaValue),
    }
}

fn table_to_json(table: &Table, depth: usize) -> Result<serde_json::Value, ConfigError> {
    let length = table.raw_len();
    if length == 0 {
        let mut map = Map::new();
        for pair in table.pairs::<Value, Value>() {
            let (key, value) = pair?;
            let Value::String(key) = key else {
                return Err(ConfigError::NonStringTableKey);
            };
            map.insert(
                key.to_str()?.as_ref().to_owned(),
                lua_to_json(value, depth)?,
            );
        }
        return Ok(serde_json::Value::Object(map));
    }

    let mut slots: Vec<Option<Value>> = vec![None; length];
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair?;
        let Value::Integer(index) = key else {
            return Err(ConfigError::NonStringTableKey);
        };
        let index = usize::try_from(index).map_err(|_| ConfigError::NonStringTableKey)?;
        if index == 0 || index > length {
            return Err(ConfigError::NonStringTableKey);
        }
        slots[index - 1] = Some(value);
    }

    let mut array = Vec::with_capacity(length);
    for value in slots {
        let Some(value) = value else {
            return Err(ConfigError::NonStringTableKey);
        };
        array.push(lua_to_json(value, depth)?);
    }
    Ok(serde_json::Value::Array(array))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::json;

    use super::{ConfigError, ConfigRuntime, ReloadableConfig};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("ouroboroswm-config-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sandbox_hides_process_and_filesystem_libraries() {
        let runtime = ConfigRuntime::new().unwrap();
        for name in [
            "os", "io", "package", "debug", "dofile", "loadfile", "require",
        ] {
            let value = runtime.eval(&format!("return {name}")).unwrap();
            assert!(value.is_null(), "{name} should be hidden");
        }
        assert_eq!(runtime.eval("return type(string)").unwrap(), json!("table"));
        assert_eq!(runtime.eval("return type(wm)").unwrap(), json!("table"));
    }

    #[test]
    fn evaluates_data_types() {
        let runtime = ConfigRuntime::new().unwrap();
        assert_eq!(runtime.eval("return nil").unwrap(), json!(null));
        assert_eq!(runtime.eval("return true").unwrap(), json!(true));
        assert_eq!(runtime.eval("return 42").unwrap(), json!(42));
        assert_eq!(runtime.eval("return 1.5").unwrap(), json!(1.5));
        assert_eq!(runtime.eval("return 'hello'").unwrap(), json!("hello"));
        assert_eq!(runtime.eval("return {1, 2, 3}").unwrap(), json!([1, 2, 3]));
        assert_eq!(
            runtime.eval("return {a = 1, b = {2, 3}}").unwrap(),
            json!({"a": 1, "b": [2, 3]})
        );
    }

    #[test]
    fn rejects_unsupported_values() {
        let runtime = ConfigRuntime::new().unwrap();
        assert!(matches!(
            runtime.eval("return function() end"),
            Err(ConfigError::UnsupportedLuaValue)
        ));
        assert!(matches!(
            runtime.eval("return 0/0"),
            Err(ConfigError::NonFiniteNumber)
        ));
        assert!(matches!(
            runtime.eval("return {[1] = 'a', key = 'b'}"),
            Err(ConfigError::UnsupportedLuaValue | ConfigError::NonStringTableKey)
        ));
    }

    #[test]
    fn surfaces_lua_errors() {
        let runtime = ConfigRuntime::new().unwrap();
        assert!(matches!(
            runtime.exec("error('boom')"),
            Err(ConfigError::Lua(_))
        ));
        assert!(matches!(
            runtime.exec("this is not lua"),
            Err(ConfigError::Lua(_))
        ));
    }

    #[test]
    fn instruction_budget_stops_infinite_loops() {
        let runtime = ConfigRuntime::with_budget(10_000).unwrap();
        let result = runtime.exec("while true do end");
        assert!(matches!(
            result,
            Err(ConfigError::InstructionBudgetExceeded | ConfigError::Lua(_))
        ));
    }

    #[test]
    fn instruction_budget_cannot_be_hidden_by_pcall() {
        let runtime = ConfigRuntime::with_budget(10_000).unwrap();
        let result = runtime.exec("pcall(function() while true do end end)");
        assert!(matches!(
            result,
            Err(ConfigError::InstructionBudgetExceeded | ConfigError::Lua(_))
        ));
    }

    #[test]
    fn calls_global_functions_and_surfaces_errors() {
        let runtime = ConfigRuntime::new().unwrap();
        runtime
            .exec("function double(value) return value * 2 end")
            .unwrap();
        assert_eq!(runtime.call("double", 21).unwrap().as_i64(), Some(42));
        assert!(matches!(
            runtime.call("missing", ()),
            Err(ConfigError::Lua(_))
        ));
        runtime
            .exec("function failing() error('boom') end")
            .unwrap();
        assert!(matches!(
            runtime.call("failing", ()),
            Err(ConfigError::Lua(_))
        ));
    }

    #[test]
    fn call_resets_the_instruction_budget_and_cannot_hide_exhaustion() {
        let runtime = ConfigRuntime::with_budget(10_000).unwrap();
        runtime
            .exec("function spin() while true do end end")
            .unwrap();
        assert!(matches!(
            runtime.call("spin", ()),
            Err(ConfigError::InstructionBudgetExceeded | ConfigError::Lua(_))
        ));
    }

    #[test]
    fn logs_are_available_to_the_host() {
        let runtime = ConfigRuntime::new().unwrap();
        runtime.exec("wm.log('hello')").unwrap();
        runtime.exec("wm.log('world')").unwrap();
        assert_eq!(runtime.take_logs(), vec!["hello", "world"]);
        assert!(runtime.take_logs().is_empty());
    }

    #[test]
    fn asset_whitelist_reads_only_inside_root() {
        let temp = TempDir::new();
        fs::write(temp.path().join("theme.txt"), "dark").unwrap();
        fs::write(temp.path().join("outside.txt"), "secret").unwrap();
        let runtime = ConfigRuntime::with_asset_root(temp.path()).unwrap();

        assert_eq!(
            runtime.eval("return wm.read_asset('theme.txt')").unwrap(),
            json!("dark")
        );
        assert!(
            runtime
                .eval("return wm.read_asset('../outside.txt')")
                .is_err()
        );
        assert!(runtime.eval("return wm.read_asset('/etc/passwd')").is_err());
        assert!(runtime.eval("return wm.read_asset('missing.txt')").is_err());
    }

    #[test]
    fn asset_bytes_use_the_same_whitelist() {
        let temp = TempDir::new();
        fs::write(temp.path().join("shader.spv"), [0x03, 0x02, 0x23, 0x07]).unwrap();
        let runtime = ConfigRuntime::with_asset_root(temp.path()).unwrap();
        assert_eq!(
            runtime.read_asset_bytes("shader.spv").unwrap(),
            vec![0x03, 0x02, 0x23, 0x07]
        );
        assert!(matches!(
            runtime.read_asset_bytes("../outside.spv"),
            Err(ConfigError::InvalidAssetPath)
        ));

        let disabled = ConfigRuntime::new().unwrap();
        assert!(matches!(
            disabled.read_asset_bytes("shader.spv"),
            Err(ConfigError::AssetsDisabled)
        ));
    }

    #[test]
    fn invokes_captured_functions_with_a_fresh_budget() {
        let runtime = ConfigRuntime::with_budget(10_000).unwrap();
        runtime.exec("function add(a, b) return a + b end").unwrap();
        let function: mlua::Function = runtime.lua().globals().get("add").unwrap();
        assert_eq!(runtime.invoke(&function, (2, 3)).unwrap().as_i64(), Some(5));

        runtime
            .exec("function spin() while true do end end")
            .unwrap();
        let spin: mlua::Function = runtime.lua().globals().get("spin").unwrap();
        assert!(matches!(
            runtime.invoke(&spin, ()),
            Err(ConfigError::InstructionBudgetExceeded | ConfigError::Lua(_))
        ));
    }

    #[test]
    fn reload_keeps_last_known_good_config() {
        let mut config = ReloadableConfig::new().unwrap();
        config.load("value = 1").unwrap();
        assert_eq!(config.current().eval("return value").unwrap(), json!(1));

        let error = config.load("value = 2; error('broken')");
        assert!(error.is_err());
        assert_eq!(config.current().eval("return value").unwrap(), json!(1));

        config.load("value = 3").unwrap();
        assert_eq!(config.current().eval("return value").unwrap(), json!(3));
    }

    #[test]
    fn reload_does_not_leak_state_from_failed_candidate() {
        let mut config = ReloadableConfig::new().unwrap();
        config.load("leaked = false").unwrap();
        let _ = config.load("leaked = true; error('broken')");
        assert_eq!(
            config.current().eval("return leaked").unwrap(),
            json!(false)
        );
    }

    #[test]
    fn exposes_the_lua_api_version() {
        let runtime = ConfigRuntime::new().unwrap();
        let version: u32 = runtime.eval("wm.api_version").unwrap().as_u64().unwrap() as u32;
        assert_eq!(version, super::LUA_API_VERSION);
    }
}
