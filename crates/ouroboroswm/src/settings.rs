//! Config file resolution and atomic autosave of inspector overrides.
//!
//! The Lua source is the base configuration. Inspector edits are stored
//! separately, keyed by object name, so reloading the Lua file never loses
//! manual tweaks and computed styles are never written to disk.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

pub const CONFIG_DIR: &str = "ouroboroswm";
pub const CONFIG_FILE: &str = "init.lua";
pub const OVERRIDES_FILE: &str = "user.json";
pub const OVERRIDES_VERSION: u32 = 1;
pub const CONFIG_ENV: &str = "OUROBOROSWM_CONFIG";
pub const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredOverrides {
    Versioned {
        version: u32,
        values: BTreeMap<String, BTreeMap<String, Value>>,
    },
    Legacy(BTreeMap<String, BTreeMap<String, Value>>),
}

/// Base config and the sidecar file with inspector overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigPaths {
    pub base: PathBuf,
    pub overrides: PathBuf,
}

impl ConfigPaths {
    /// Explicit `--config`/env path wins; otherwise use the XDG config dir.
    #[must_use]
    pub fn resolve(explicit: Option<&Path>) -> Self {
        let base = explicit.map_or_else(default_config_path, Path::to_path_buf);
        let overrides = base.parent().map_or_else(
            || PathBuf::from(OVERRIDES_FILE),
            |dir| dir.join(OVERRIDES_FILE),
        );
        Self { base, overrides }
    }

    /// Resolution used by the binary: `OUROBOROSWM_CONFIG` then XDG.
    #[must_use]
    pub fn from_env() -> Self {
        let explicit = std::env::var_os(CONFIG_ENV).map(PathBuf::from);
        Self::resolve(explicit.as_deref())
    }
}

fn default_config_path() -> PathBuf {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    root.join(CONFIG_DIR).join(CONFIG_FILE)
}

/// Reads the user config, falling back to the embedded source if it is absent.
pub fn load_source(path: &Path, fallback: &str) -> io::Result<String> {
    match fs::read_to_string(path) {
        Ok(source) => Ok(source),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(fallback.to_owned()),
        Err(error) => Err(error),
    }
}

/// Per-object inspector edits, persisted as `{ "name": { "prop": value } }`.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    values: BTreeMap<String, BTreeMap<String, Value>>,
    dirty_since: Option<Instant>,
}

impl Overrides {
    /// Loads the sidecar. A missing file is an empty override set; malformed
    /// JSON is reported so the caller can keep the last-known-good state.
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(source) => {
                let stored: StoredOverrides = serde_json::from_str(&source)
                    .map_err(|error| format!("invalid overrides {}: {error}", path.display()))?;
                let values = match stored {
                    StoredOverrides::Versioned { version, values } => {
                        if version > OVERRIDES_VERSION {
                            return Err(format!(
                                "unsupported overrides version {version} in {} (expected <= {OVERRIDES_VERSION})",
                                path.display()
                            ));
                        }
                        values
                    }
                    // Version 0 files were written as a bare path -> properties map.
                    StoredOverrides::Legacy(values) => values,
                };
                Ok(Self {
                    values,
                    dirty_since: None,
                })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("cannot read overrides {}: {error}", path.display())),
        }
    }

    /// All persisted properties of one object.
    #[allow(dead_code)] // used by tests and the upcoming inspector UI
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&BTreeMap<String, Value>> {
        self.values.get(name)
    }

    /// Iterates every named object and its overrides.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &BTreeMap<String, Value>)> {
        self.values.iter()
    }

    /// Records an edit and starts the debounce window.
    pub fn set(&mut self, name: &str, property: &str, value: Value) {
        self.values
            .entry(name.to_owned())
            .or_default()
            .insert(property.to_owned(), value);
        self.dirty_since = Some(Instant::now());
    }

    /// Removes one property; an empty object entry is dropped.
    #[allow(dead_code)] // used by the upcoming inspector reset path
    pub fn remove(&mut self, name: &str, property: &str) {
        if let Some(properties) = self.values.get_mut(name) {
            properties.remove(property);
            if properties.is_empty() {
                self.values.remove(name);
            }
            self.dirty_since = Some(Instant::now());
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty_since.is_some()
    }

    /// Writes after `AUTOSAVE_DEBOUNCE`; returns whether a write happened.
    pub fn save_if_due(&mut self, path: &Path, now: Instant) -> io::Result<bool> {
        if self
            .dirty_since
            .is_some_and(|since| now.duration_since(since) >= AUTOSAVE_DEBOUNCE)
        {
            self.save_now(path)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Writes immediately with temp-file + rename; never leaves a partial file.
    pub fn save_now(&mut self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension("json.tmp");
        let payload = serde_json::json!({
            "version": OVERRIDES_VERSION,
            "values": self.values,
        });
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        fs::write(&temp, bytes)?;
        fs::rename(&temp, path)?;
        self.dirty_since = None;
        Ok(())
    }
}

/// Everything needed to build a config-driven frontend.
#[derive(Clone, Debug)]
pub struct ConfigInput {
    pub source: String,
    pub paths: ConfigPaths,
    pub overrides: Overrides,
}

impl ConfigInput {
    /// Loads the base Lua file (or embedded fallback) and the override sidecar.
    /// Malformed overrides are logged and ignored rather than killing the WM.
    pub fn load(paths: ConfigPaths, fallback: &str) -> Result<Self, String> {
        let source = load_source(&paths.base, fallback)
            .map_err(|error| format!("cannot read config {}: {error}", paths.base.display()))?;
        let overrides = Overrides::load(&paths.overrides).unwrap_or_else(|error| {
            eprintln!("{error}; starting without persisted inspector edits");
            Overrides::default()
        });
        Ok(Self {
            source,
            paths,
            overrides,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{AUTOSAVE_DEBOUNCE, ConfigPaths, OVERRIDES_VERSION, Overrides, load_source};
    use serde_json::json;
    use std::fs;
    use std::path::Path;
    use std::time::Instant;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ouroboroswm-settings-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_config_uses_the_embedded_fallback() {
        let dir = temp_dir("missing");
        let source = load_source(&dir.join("init.lua"), "fallback").unwrap();
        assert_eq!(source, "fallback");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explicit_path_places_overrides_next_to_the_config() {
        let paths = ConfigPaths::resolve(Some(Path::new("/tmp/custom/init.lua")));
        assert_eq!(paths.base, Path::new("/tmp/custom/init.lua"));
        assert_eq!(paths.overrides, Path::new("/tmp/custom/user.json"));
    }

    #[test]
    fn overrides_round_trip_and_save_atomically() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("user.json");
        let mut overrides = Overrides::default();
        overrides.set("panel", "background", json!("#112233"));
        overrides.set("window", "title_height", json!(30.0));
        overrides.save_now(&path).unwrap();

        let loaded = Overrides::load(&path).unwrap();
        assert_eq!(
            loaded
                .get("panel")
                .and_then(|props| props.get("background")),
            Some(&json!("#112233"))
        );
        assert_eq!(
            loaded
                .get("window")
                .and_then(|props| props.get("title_height")),
            Some(&json!(30.0))
        );
        assert!(!path.with_extension("json.tmp").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removals_drop_empty_objects_and_save_only_after_debounce() {
        let dir = temp_dir("debounce");
        let path = dir.join("user.json");
        let mut overrides = Overrides::default();
        overrides.set("panel", "background", json!("#112233"));
        overrides.remove("panel", "background");
        assert!(overrides.get("panel").is_none());

        let just_now = Instant::now();
        assert!(!overrides.save_if_due(&path, just_now).unwrap());
        assert!(!path.exists());

        overrides.set("panel", "background", json!("#445566"));
        let later = Instant::now() + AUTOSAVE_DEBOUNCE + AUTOSAVE_DEBOUNCE;
        assert!(overrides.save_if_due(&path, later).unwrap());
        assert!(path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_overrides_are_reported() {
        let dir = temp_dir("malformed");
        let path = dir.join("user.json");
        fs::write(&path, "not json").unwrap();
        assert!(Overrides::load(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overrides_are_saved_with_a_schema_version() {
        let dir = temp_dir("versioned");
        let path = dir.join("user.json");
        let mut overrides = Overrides::default();
        overrides.set("panel", "background", json!("#112233"));
        overrides.save_now(&path).unwrap();

        let stored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored["version"], json!(OVERRIDES_VERSION));
        assert_eq!(stored["values"]["panel"]["background"], json!("#112233"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_unversioned_overrides_still_load() {
        let dir = temp_dir("legacy");
        let path = dir.join("user.json");
        fs::write(&path, r##"{"panel":{"background":"#112233"}}"##).unwrap();
        let loaded = Overrides::load(&path).unwrap();
        assert_eq!(
            loaded
                .get("panel")
                .and_then(|props| props.get("background")),
            Some(&json!("#112233"))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn future_override_versions_are_rejected() {
        let dir = temp_dir("future");
        let path = dir.join("user.json");
        fs::write(
            &path,
            serde_json::to_string(&json!({
                "version": OVERRIDES_VERSION + 1,
                "values": {},
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(Overrides::load(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
