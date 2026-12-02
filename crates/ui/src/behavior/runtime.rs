use super::*;

impl BehaviorRuntime {
    /// Runtime used when a configuration declares no `ui()`.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            runtime: None,
            type_defs: HashMap::new(),
            nodes: HashMap::new(),
            global: BehaviorOverride::default(),
            materials: Vec::new(),
            commands: CommandTable::default(),
            session: SessionQueue::default(),
        }
    }

    pub(crate) fn new(
        runtime: ConfigRuntime,
        type_defs: HashMap<String, BehaviorOverride>,
        nodes: HashMap<ObjectId, BehaviorNode>,
        global: BehaviorOverride,
        materials: Vec<UiMaterial>,
        commands: CommandTable,
        session: SessionQueue,
    ) -> Self {
        Self {
            runtime: Some(runtime),
            type_defs,
            nodes,
            global,
            materials,
            commands,
            session,
        }
    }

    /// Takes session actions queued by `wm.session` since the last call.
    ///
    /// The compositor drains this once per poll and runs the fixed commands;
    /// Lua handlers only enqueue, so they never block the event loop.
    #[must_use]
    pub fn take_session_actions(&self) -> Vec<SessionAction> {
        self.session.drain()
    }

    /// Runs a command declared with `wm.command`.
    ///
    /// The argv comes from the declaration, never from the caller; unknown
    /// names and empty argv are rejected without touching the process table.
    pub fn exec_command(&self, name: &str) -> Result<u32, String> {
        let table = self.commands.borrow();
        let argv = table
            .get(name)
            .ok_or_else(|| format!("unknown command `{name}`; declare it with wm.command"))?;
        spawn_detached(argv)
    }

    #[must_use]
    pub fn materials(&self) -> &[UiMaterial] {
        &self.materials
    }

    #[must_use]
    pub fn has_behavior(&self, id: ObjectId) -> bool {
        self.nodes.contains_key(&id)
    }

    /// Whether the object or one of its ancestors handles a pointer gesture.
    ///
    /// Such an object owns the whole press/release/click sequence even when it
    /// only declares `on_click`: otherwise the press would leak to the client
    /// underneath and the click could never fire.
    #[must_use]
    pub fn wants_pointer(&self, tree: &ObjectTree, id: ObjectId) -> bool {
        let mut current = Some(id);
        while let Some(id) = current {
            if let Some(node) = self.nodes.get(&id) {
                // Client windows forward presses to the surface unless a
                // handler explicitly consumes them. Focus/raise policy may be
                // declared on `window`, but it must not steal the gesture.
                if node.type_name == "window" {
                    current = tree.parent(id).ok().flatten();
                    continue;
                }
                let handles = |kind| {
                    node.overrides.handlers.contains_key(&kind)
                        || self
                            .type_defs
                            .get(&node.type_name)
                            .is_some_and(|definition| definition.handlers.contains_key(&kind))
                };
                if handles(EventKind::PointerDown)
                    || handles(EventKind::PointerUp)
                    || handles(EventKind::Click)
                {
                    return true;
                }
            }
            current = tree.parent(id).ok().flatten();
        }
        false
    }

    /// Whether any type or object declares an `on_frame` handler.
    ///
    /// The compositor uses this to avoid scanning the tree for animation
    /// targets (and requesting frames) when the configuration has no
    /// animations at all.
    #[must_use]
    pub fn has_frame_handlers(&self) -> bool {
        self.has_handlers(EventKind::Frame)
    }

    /// Whether any type or object declares an `on_timer` handler.
    #[must_use]
    pub fn has_timer_handlers(&self) -> bool {
        self.has_handlers(EventKind::Timer)
    }

    fn has_handlers(&self, kind: EventKind) -> bool {
        self.type_defs
            .values()
            .any(|definition| definition.handlers.contains_key(&kind))
            || self
                .nodes
                .values()
                .any(|node| node.overrides.handlers.contains_key(&kind))
    }

    /// Whether `id` resolves an `on_frame` handler from its object override or
    /// its type. The handler itself is resolved lazily on dispatch.
    #[must_use]
    pub fn is_frame_target(&self, inspector: &Inspector, id: ObjectId) -> bool {
        self.is_handler_target(inspector, id, EventKind::Frame)
    }

    /// Whether `id` resolves an `on_timer` handler from its object override or
    /// its type.
    #[must_use]
    pub fn is_timer_target(&self, inspector: &Inspector, id: ObjectId) -> bool {
        self.is_handler_target(inspector, id, EventKind::Timer)
    }

    fn is_handler_target(&self, inspector: &Inspector, id: ObjectId, kind: EventKind) -> bool {
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            if node.overrides.handlers.contains_key(&kind) {
                return true;
            }
            type_name = Some(node.type_name.as_str());
        }
        let type_name = type_name.or_else(|| {
            inspector
                .bound_type(id)
                .ok()
                .and_then(|type_id| inspector.registry().name(type_id).ok())
        });
        type_name.is_some_and(|name| {
            self.type_defs
                .get(name)
                .is_some_and(|definition| definition.handlers.contains_key(&kind))
        })
    }

    /// Resolved `on_timer` interval for `id`: object override, then type
    /// declaration, then [`DEFAULT_TIMER_INTERVAL_MS`].
    #[must_use]
    pub fn timer_interval_ms(&self, inspector: &Inspector, id: ObjectId) -> u64 {
        let mut interval = None;
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            interval = node.overrides.timer_interval_ms;
            type_name = Some(node.type_name.as_str());
        }
        let type_name = type_name.or_else(|| {
            inspector
                .bound_type(id)
                .ok()
                .and_then(|type_id| inspector.registry().name(type_id).ok())
        });
        interval
            .or_else(|| type_name.and_then(|name| self.type_defs.get(name)?.timer_interval_ms))
            .unwrap_or(DEFAULT_TIMER_INTERVAL_MS)
    }

    /// Minimum interval between `on_frame` dispatches for `id`.
    ///
    /// Zero means every compositor tick. Object overrides win over the type
    /// declaration, matching handler resolution.
    #[must_use]
    pub fn frame_interval_ms(&self, inspector: &Inspector, id: ObjectId) -> u64 {
        let mut interval = None;
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            interval = node.overrides.frame_interval_ms;
            type_name = Some(node.type_name.as_str());
        }
        let type_name = type_name.or_else(|| {
            inspector
                .bound_type(id)
                .ok()
                .and_then(|type_id| inspector.registry().name(type_id).ok())
        });
        interval
            .or_else(|| type_name.and_then(|name| self.type_defs.get(name)?.frame_interval_ms))
            .unwrap_or(0)
    }

    /// Dispatches one `dt_ms` animation tick to the object's `on_frame`
    /// handler.
    ///
    /// Unlike pointer/key events, frame handlers do not bubble: an animation
    /// belongs to the object that declared it. Returns `None` when the object
    /// has no handler. `nil` or `false` asks the caller to stop animating this
    /// object; a table reuses the normal handler outcome (`set`, `rect`,
    /// `windows`, ...) and may add `stop = true`.
    #[must_use]
    pub fn dispatch_frame(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        target: ObjectId,
        dt_ms: f64,
    ) -> Option<BehaviorOutcome> {
        self.dispatch_periodic(
            tree,
            inspector,
            styles,
            names,
            EventKind::Frame,
            target,
            dt_ms,
            true,
        )
    }

    /// Dispatches one `dt_ms` timer tick to the object's `on_timer` handler.
    ///
    /// Unlike `on_frame`, `nil`/`false` is an ordinary no-op: a timer only
    /// stops on `{ stop = true }` or on an error. `dt_ms` is the real time
    /// since the previous tick of this timer (the first tick reports the time
    /// elapsed since the timer was armed, which is normally its interval).
    /// `event.time` carries the local wall clock (`hour`, `minute`, `second`,
    /// `year`, `month`, `day`, `weekday`, `utc_offset_seconds`), so a Lua clock
    /// can format `HH:MM` without the sandboxed `os` library.
    /// Timer handlers do not bubble.
    #[must_use]
    pub fn dispatch_timer(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        target: ObjectId,
        dt_ms: f64,
    ) -> Option<BehaviorOutcome> {
        self.dispatch_periodic(
            tree,
            inspector,
            styles,
            names,
            EventKind::Timer,
            target,
            dt_ms,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_periodic(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        dt_ms: f64,
        nil_stops: bool,
    ) -> Option<BehaviorOutcome> {
        let runtime = self.runtime.as_ref()?;
        let function = self.handler_for(inspector, target, kind)?;
        let mut outcome = BehaviorOutcome::default();
        let self_table = match self.self_table(runtime, tree, inspector, styles, names, target) {
            Ok(table) => table,
            Err(error) => {
                outcome.errors.push(error.to_string());
                return Some(outcome);
            }
        };
        let event = match self.event_table(
            runtime,
            tree,
            inspector,
            names,
            kind,
            target,
            target,
            0.0,
            0.0,
            None,
            None,
            KeyMods::default(),
            None,
            None,
            None,
        ) {
            Ok(table) => table,
            Err(error) => {
                outcome.errors.push(error.to_string());
                return Some(outcome);
            }
        };
        if let Err(error) = event.set("dt_ms", dt_ms) {
            outcome.errors.push(error.to_string());
            return Some(outcome);
        }
        if kind == EventKind::Timer
            && let Err(error) = event_time_table(runtime, &event)
        {
            outcome.errors.push(error.to_string());
            return Some(outcome);
        }

        let value = match runtime.invoke(&function, (self_table, event)) {
            Ok(value) => value,
            Err(error) => {
                outcome.errors.push(error.to_string());
                outcome.stop = true;
                return Some(outcome);
            }
        };
        // For `on_frame`, `nil`/`false` is the cheap cancellation signal: no
        // further frames are requested for this object until the config is
        // rebuilt. Timers keep running because they are periodic by nature.
        let stop = nil_stops && matches!(value, Value::Nil | Value::Boolean(false));
        match parse_handler_result(value) {
            Ok(result) => {
                outcome.consumed |= result.consumed;
                outcome.effects.extend(result.effects);
                if let Some(presentation) = result.presentation {
                    outcome.presentation = Some(presentation);
                }
                outcome.stop = stop || result.stop;
            }
            Err(error) => {
                outcome.errors.push(error.to_string());
                outcome.stop = true;
            }
        }
        Some(outcome)
    }

    /// Dispatches an event to the target object and its ancestors.
    ///
    /// The first handler that returns `true` (or `{ consume = true }`) stops
    /// bubbling. Handler errors are collected in the outcome and do not stop
    /// the chain.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
    ) -> BehaviorOutcome {
        self.dispatch_with_mods(
            tree,
            inspector,
            styles,
            names,
            kind,
            target,
            x,
            y,
            button,
            key,
            KeyMods::default(),
        )
    }

    /// Like [`BehaviorRuntime::dispatch`], but exposes keyboard modifiers to
    /// Lua key handlers.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_with_mods(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
    ) -> BehaviorOutcome {
        self.dispatch_chain(
            tree, inspector, styles, names, kind, target, x, y, button, key, mods, true, None, None,
        )
    }

    /// Dispatches one touch phase to the target object and its ancestors.
    ///
    /// `touch_id` is libinput's slot id (negative when untracked). Handlers
    /// that only declare pointer events are reused as a compatibility fallback;
    /// a config can opt into touch-specific behavior with `on_touch_*`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_touch(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        touch_id: i32,
    ) -> BehaviorOutcome {
        self.dispatch_chain(
            tree,
            inspector,
            styles,
            names,
            kind,
            target,
            x,
            y,
            None,
            None,
            KeyMods::default(),
            true,
            None,
            Some(touch_id),
        )
    }

    /// Dispatches a client-initiated window request directly to that window.
    ///
    /// `edges` is only meaningful for `window_resize_request` and is exposed as
    /// `event.edges` (`"left"`, `"top_right"`, ...). The event never bubbles.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_window_request(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        edges: Option<&str>,
    ) -> BehaviorOutcome {
        self.dispatch_chain(
            tree,
            inspector,
            styles,
            names,
            kind,
            target,
            x,
            y,
            None,
            None,
            KeyMods::default(),
            false,
            edges,
            None,
        )
    }

    /// Dispatches an event to exactly one object, never to its ancestors.
    ///
    /// Used for client-initiated window protocol requests: the request belongs
    /// to that window, so bubbling it into shell objects would invent policy
    /// the Lua config never declared.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_direct(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
    ) -> BehaviorOutcome {
        self.dispatch_chain(
            tree, inspector, styles, names, kind, target, x, y, button, key, mods, false, None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_chain(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
        bubble: bool,
        edges: Option<&str>,
        touch: Option<i32>,
    ) -> BehaviorOutcome {
        let mut outcome = BehaviorOutcome::default();
        let Some(runtime) = &self.runtime else {
            return outcome;
        };

        let next = |id: ObjectId| {
            if bubble {
                tree.parent(id).ok().flatten()
            } else {
                None
            }
        };

        let mut current = Some(target);
        while let Some(id) = current {
            let function = self.handler_for(inspector, id, kind);
            let Some(function) = function else {
                current = next(id);
                continue;
            };

            let self_table = match self.self_table(runtime, tree, inspector, styles, names, id) {
                Ok(table) => table,
                Err(error) => {
                    outcome.errors.push(error.to_string());
                    return outcome;
                }
            };
            let event = match self.event_table(
                runtime, tree, inspector, names, kind, target, id, x, y, button, key, mods, None,
                edges, touch,
            ) {
                Ok(table) => table,
                Err(error) => {
                    outcome.errors.push(error.to_string());
                    return outcome;
                }
            };

            let value = match runtime.invoke(&function, (self_table, event)) {
                Ok(value) => value,
                Err(error) => {
                    outcome.errors.push(error.to_string());
                    current = next(id);
                    continue;
                }
            };

            match parse_handler_result(value) {
                Ok(result) => {
                    outcome.effects.extend(result.effects);
                    if let Some(presentation) = result.presentation {
                        outcome.presentation = Some(presentation);
                    }
                    if result.consumed {
                        outcome.consumed = true;
                        break;
                    }
                }
                Err(error) => outcome.errors.push(error.to_string()),
            }

            current = next(id);
        }

        outcome
    }

    /// Dispatches an event to the global `wm.global` handler.
    ///
    /// Global handlers are independent of the object under the pointer, so
    /// window-manager shortcuts keep working with no focused client. They run
    /// before per-object handlers and consume the event on `true`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_global(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
    ) -> BehaviorOutcome {
        let Some(target) = tree.focused().or_else(|| tree.roots().first().copied()) else {
            return BehaviorOutcome::default();
        };
        self.dispatch_global_for(
            tree, inspector, names, target, kind, x, y, button, key, mods, None,
        )
    }

    /// Dispatches one touchpad gesture phase to the global `on_gesture`.
    ///
    /// Gestures are window-manager policy, so they never bubble to an object:
    /// only `wm.global` can declare `on_gesture` (the config loader rejects it
    /// on types and objects). Claiming `begin` keeps the whole sequence in Lua;
    /// an unclaimed sequence is forwarded to the focused client by the
    /// compositor. `target` is the tree target used by window actions.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_gesture(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        names: &HashMap<ObjectId, String>,
        target: ObjectId,
        gesture: &GestureInput,
        x: f64,
        y: f64,
    ) -> BehaviorOutcome {
        self.dispatch_global_for(
            tree,
            inspector,
            names,
            target,
            EventKind::Gesture,
            x,
            y,
            None,
            None,
            KeyMods::default(),
            Some(gesture),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_global_for(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        names: &HashMap<ObjectId, String>,
        target: ObjectId,
        kind: EventKind,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
        gesture: Option<&GestureInput>,
    ) -> BehaviorOutcome {
        let mut outcome = BehaviorOutcome::default();
        let Some(runtime) = &self.runtime else {
            return outcome;
        };
        let Some(handler_key) = self.global.handlers.get(&kind) else {
            return outcome;
        };
        let Ok(function) = runtime.lua().registry_value::<Function>(handler_key) else {
            return outcome;
        };
        let event = match self.event_table(
            runtime, tree, inspector, names, kind, target, target, x, y, button, key, mods,
            gesture, None, None,
        ) {
            Ok(table) => table,
            Err(error) => {
                outcome.errors.push(error.to_string());
                return outcome;
            }
        };
        let value = match runtime.invoke(&function, event) {
            Ok(value) => value,
            Err(error) => {
                outcome.errors.push(error.to_string());
                return outcome;
            }
        };
        match parse_handler_result(value) {
            Ok(result) => {
                outcome.effects.extend(result.effects);
                if let Some(presentation) = result.presentation {
                    outcome.presentation = Some(presentation);
                }
                outcome.consumed = result.consumed;
            }
            Err(error) => outcome.errors.push(error.to_string()),
        }
        outcome
    }

    /// Runs the object's `draw` function, if any.
    ///
    /// Returns `None` when no draw function exists. Malformed commands are
    /// reported through `errors` and the whole object falls back to its default
    /// drawing.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        id: ObjectId,
        width: f32,
        height: f32,
    ) -> Option<Result<Vec<UiDrawCommand>, String>> {
        let runtime = self.runtime.as_ref()?;
        let function = self.draw_for(inspector, id)?;
        let self_table = self
            .self_table(runtime, tree, inspector, styles, names, id)
            .map_err(|error| error.to_string())
            .ok()?;
        let ctx = runtime
            .lua()
            .create_table()
            .and_then(|table| {
                table.set("width", width)?;
                table.set("height", height)?;
                Ok(table)
            })
            .ok()?;
        // `ctx.windows` lists only windows the scene currently shows, so a
        // hidden/minimized client never leaks into decorative chrome.
        // `ctx.all_windows` is the policy view: same rows, but it also
        // includes hidden and minimized windows so a taskbar can offer a
        // restore action. `event.windows` has always exposed the full list.
        let windows = match windows_table(runtime, tree, inspector, names, true) {
            Ok(windows) => windows,
            Err(error) => return Some(Err(error.to_string())),
        };
        if let Err(error) = ctx.set("windows", windows) {
            return Some(Err(error.to_string()));
        }
        let all_windows = match windows_table(runtime, tree, inspector, names, false) {
            Ok(windows) => windows,
            Err(error) => return Some(Err(error.to_string())),
        };
        if let Err(error) = ctx.set("all_windows", all_windows) {
            return Some(Err(error.to_string()));
        }

        match runtime.invoke(&function, (self_table, ctx)) {
            Ok(Value::Nil) => None,
            Ok(value) => Some(parse_draw_commands(&self.materials, value)),
            Err(error) => Some(Err(error.to_string())),
        }
    }

    fn handler_for(
        &self,
        inspector: &Inspector,
        id: ObjectId,
        kind: EventKind,
    ) -> Option<Function> {
        self.handler_for_kind(inspector, id, kind).or_else(|| {
            kind.pointer_fallback()
                .and_then(|fallback| self.handler_for_kind(inspector, id, fallback))
        })
    }

    fn handler_for_kind(
        &self,
        inspector: &Inspector,
        id: ObjectId,
        kind: EventKind,
    ) -> Option<Function> {
        let runtime = self.runtime.as_ref()?;
        let mut key = None;
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            key = node.overrides.handlers.get(&kind);
            type_name = Some(node.type_name.as_str());
        }
        if key.is_none() {
            type_name = type_name.or_else(|| {
                inspector
                    .bound_type(id)
                    .ok()
                    .and_then(|type_id| inspector.registry().name(type_id).ok())
            });
        }
        let key = key
            .or_else(|| type_name.and_then(|name| self.type_defs.get(name)?.handlers.get(&kind)))?;
        runtime.lua().registry_value::<Function>(key).ok()
    }

    fn draw_for(&self, inspector: &Inspector, id: ObjectId) -> Option<Function> {
        let runtime = self.runtime.as_ref()?;
        let mut key = None;
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            key = node.overrides.draw.as_ref();
            type_name = Some(node.type_name.as_str());
        }
        if key.is_none() {
            type_name = type_name.or_else(|| {
                inspector
                    .bound_type(id)
                    .ok()
                    .and_then(|type_id| inspector.registry().name(type_id).ok())
            });
        }
        let key =
            key.or_else(|| type_name.and_then(|name| self.type_defs.get(name)?.draw.as_ref()))?;
        runtime.lua().registry_value::<Function>(key).ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn self_table(
        &self,
        runtime: &ConfigRuntime,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        id: ObjectId,
    ) -> Result<Table, ConfigError> {
        let object = tree
            .object(id)
            .map_err(|error| ConfigError::Lua(mlua::Error::runtime(error.to_string())))?;
        let table = runtime.lua().create_table()?;
        table.set("id", i64::try_from(id.get()).unwrap_or(i64::MAX))?;
        let type_name = inspector
            .bound_type(id)
            .ok()
            .and_then(|type_id| inspector.registry().name(type_id).ok())
            .unwrap_or("object");
        table.set("type", type_name)?;
        table.set("name", names.get(&id).cloned())?;
        table.set("z", object.z())?;
        table.set("visible", object.visible())?;
        table.set("focused", tree.focused() == Some(id))?;

        let rect = object.rect();
        let rect_table = runtime.lua().create_table()?;
        rect_table.set("x", rect.x)?;
        rect_table.set("y", rect.y)?;
        rect_table.set("width", rect.width)?;
        rect_table.set("height", rect.height)?;
        table.set("rect", rect_table)?;

        let attributes = runtime.lua().create_table()?;
        if let Some(style) = styles.and_then(|styles| styles.effective(id)) {
            for (name, value) in style.iter() {
                attributes.set(name, json_to_lua(runtime.lua(), value)?)?;
            }
        } else if let Ok(type_id) = inspector.bound_type(id)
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
        table.set("attributes", attributes)?;
        Ok(table)
    }

    #[allow(clippy::too_many_arguments)]
    fn event_table(
        &self,
        runtime: &ConfigRuntime,
        tree: &ObjectTree,
        inspector: &Inspector,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        current: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
        gesture: Option<&GestureInput>,
        edges: Option<&str>,
        touch: Option<i32>,
    ) -> Result<Table, ConfigError> {
        let table = runtime.lua().create_table()?;
        table.set("kind", kind.name())?;
        table.set("x", x)?;
        table.set("y", y)?;
        table.set("button", button)?;
        table.set("key", key)?;
        table.set("alt", mods.alt)?;
        table.set("ctrl", mods.ctrl)?;
        table.set("shift", mods.shift)?;
        table.set("super", mods.super_key)?;
        table.set("text", mods.text.map(|character| character.to_string()))?;
        if let Some(touch) = touch {
            table.set("touch_id", touch)?;
        }
        if let Some(edges) = edges {
            table.set("edges", edges)?;
        }
        table.set("target", i64::try_from(target.get()).unwrap_or(i64::MAX))?;
        table.set("object", i64::try_from(current.get()).unwrap_or(i64::MAX))?;
        if let Some(gesture) = gesture {
            table.set("gesture", gesture.kind.name())?;
            table.set("phase", gesture.phase.name())?;
            table.set("fingers", gesture.fingers)?;
            table.set("dx", gesture.dx)?;
            table.set("dy", gesture.dy)?;
            table.set("scale", gesture.scale)?;
            table.set("rotation", gesture.rotation)?;
            table.set("cancelled", gesture.cancelled)?;
        }

        let rect = tree
            .object(current)
            .map_err(|error| ConfigError::Lua(mlua::Error::runtime(error.to_string())))?
            .rect();
        let local = runtime.lua().create_table()?;
        local.set("x", x - f64::from(rect.x))?;
        local.set("y", y - f64::from(rect.y))?;
        table.set("local_x", x - f64::from(rect.x))?;
        table.set("local_y", y - f64::from(rect.y))?;
        table.set("local", local)?;

        let screen = tree
            .roots()
            .first()
            .and_then(|root| tree.object(*root).ok())
            .map_or((0.0, 0.0), |root| {
                (f64::from(root.rect().width), f64::from(root.rect().height))
            });
        let screen_table = runtime.lua().create_table()?;
        screen_table.set("width", screen.0)?;
        screen_table.set("height", screen.1)?;
        table.set("screen", screen_table)?;

        table.set(
            "windows",
            windows_table(runtime, tree, inspector, names, false)?,
        )?;
        Ok(table)
    }
}

/// Local wall-clock fields attached to `on_timer` events.
///
/// The sandbox hides `os`, so the Rust side reads the system clock once per
/// timer tick and hands Lua plain data. Formatting policy (24h/12h, date)
/// stays in the configuration; this function never decides how time is shown.
fn event_time_table(runtime: &ConfigRuntime, event: &Table) -> Result<(), ConfigError> {
    let now = chrono::Local::now();
    let time = runtime.lua().create_table()?;
    time.set("hour", now.hour())?;
    time.set("minute", now.minute())?;
    time.set("second", now.second())?;
    time.set("year", now.year())?;
    time.set("month", now.month())?;
    time.set("day", now.day())?;
    time.set("weekday", now.weekday().number_from_monday())?;
    time.set("utc_offset_seconds", now.offset().fix().local_minus_utc())?;
    event.set("time", time)?;
    Ok(())
}
