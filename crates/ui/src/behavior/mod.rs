//! Lua behavior: event handlers, custom draw commands and SPIR-V materials.
//!
//! The implementation is split into declarations ([`types`]), the runtime that
//! dispatches events and builds draw lists ([`runtime`]), and the Lua result
//! parsers ([`parse`]).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use chrono::{Datelike, Offset, Timelike};
use mlua::{Function, RegistryKey, Table, Value};
use ouroboroswm_config::{ConfigError, ConfigRuntime};
use ouroboroswm_core::{ObjectId, ObjectTree, Point, Rect};
use ouroboroswm_inspect::{AttributeKind, Inspector};
use ouroboroswm_ui_ir::StableKey;
use serde_json::Value as JsonValue;

use crate::StyleRuntime;
use crate::session::{SessionAction, SessionQueue};

mod parse;
mod runtime;
mod types;

pub(crate) use self::parse::{BehaviorMap, parse_behavior, spawn_detached};
pub use self::parse::{has_functions, set_child_environment};
pub(crate) use self::parse::{
    json_to_lua, parse_draw_commands, parse_handler_result, windows_table,
};
pub use self::types::*;
