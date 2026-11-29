-- Default OuroborosWM configuration.
--
-- The file contains data plus the layout entry point. The Rust core has no
-- tiling/floating algorithms: `layout(ctx)` below receives a snapshot of the
-- object tree and returns the rectangles that should be applied. See the
-- `ouroboroswm-layout` crate docs for the full context/result API.

config = {
    name = "OuroborosWM",
    desktop = {
        width = 1920,
        height = 1080,
        background = "#11111b",
    },
    panel = {
        height = 32,
        background = "#1e1e2e",
        foreground = "#cdd6f4",
    },
    focus = {
        border = "#89b4fa",
        width = 2,
    },
    layout = {
        -- "floating" keeps client windows at their current geometry; "tile"
        -- arranges them in a single row below the panel.
        window_mode = "floating",
        gap = 8,
    },
}

local function rect(object, x, y, width, height)
    return { id = object.id, x = x, y = y, width = width, height = height }
end

-- Declarative UI. The Rust core only creates the root; every visible shell
-- object below is an ordinary tree node on the same API as client windows.
-- `ui()` is called by the UI loader and never by the layout engine.
function ui()
    -- One-shot startup animation: the badge slides in during the first quarter
    -- second, then `stop = true` lets the compositor go idle again.
    local badge_slide_ms = 0
    local badge_start_x = -88
    local badge_target_x = 8
    local badge_duration_ms = 240

    wm.type("badge", {
        attributes = {
            { name = "label", kind = "string", default = "badge" },
            { name = "background", kind = "color", default = "#313244" },
        },
        -- Type-level draw: coordinates are local to the object rect. Built-in
        -- rectangle/text commands go through the same Vulkan scene renderer.
        draw = function(self, ctx)
            return {
                {
                    x = 0,
                    y = 0,
                    width = self.rect.width,
                    height = self.rect.height,
                    color = self.attributes.background or "#89b4fa",
                },
                {
                    text = self.attributes.label or "badge",
                    x = 6,
                    y = 4,
                    size = 12,
                    color = "#11111b",
                    z = 1,
                },
            }
        end,
        -- Type-level handler, inherited by every badge instance.
        on_click = function(self, event)
            return { consume = true, set = { background = "#f38ba8" } }
        end,
        -- Per-object animation, driven by real elapsed milliseconds. Returning
        -- `nil`/`false` (or `stop = true`) stops further frame requests for
        -- this object; `rect` is applied through the same outcome path as any
        -- other handler.
        on_frame = function(self, event)
            badge_slide_ms = badge_slide_ms + event.dt_ms
            local t = math.min(1, badge_slide_ms / badge_duration_ms)
            local x = badge_start_x + (badge_target_x - badge_start_x) * t
            local rect = {
                x = x,
                y = self.rect.y,
                width = self.rect.width,
                height = self.rect.height,
            }
            if t >= 1 then
                return { stop = true, rect = rect }
            end
            return { rect = rect }
        end,
    })

    -- Client windows are ordinary objects of the built-in `window` type.
    -- This behavior is the entire window chrome and policy layer: the Rust
    -- compositor only creates the surface and applies the returned actions.
    -- Interactive move/resize is pure Lua policy. The engine only hit-tests,
    -- sends pointer events, and applies the rect returned here.
    local window_drag = nil

    -- Workspace / focus-stack state is pure Lua policy. Per-window state lives
    -- in the window's `workspace`/`minimized`/`maximized`/`restore_rect`
    -- attributes, so it survives hot reload and the inspector's user.json.
    local current_workspace = 1
    local workspace_limit = 9

    local function window_attribute(window, name, default)
        local attributes = window.attributes or {}
        local value = attributes[name]
        if value == nil then
            return default
        end
        return value
    end

    local function window_workspace(window)
        return math.floor(window_attribute(window, "workspace", 1))
    end

    local function window_minimized(window)
        return window_attribute(window, "minimized", false) == true
    end

    local function window_maximized(window)
        return window_attribute(window, "maximized", false) == true
    end

    local function format_rect(value)
        return string.format("%g,%g,%g,%g", value.x, value.y, value.width, value.height)
    end

    local function parse_rect(text)
        if type(text) ~= "string" then
            return nil
        end
        local x, y, width, height = text:match("^([%-%d%.]+),([%-%d%.]+),([%-%d%.]+),([%-%d%.]+)$")
        if not x then
            return nil
        end
        return { x = tonumber(x), y = tonumber(y), width = tonumber(width), height = tonumber(height) }
    end

    -- Titlebar buttons are pure Lua chrome: the same rectangles are used for
    -- drawing and hit-testing, so there is no Rust-side button table.
    local function window_buttons(self)
        local a = self.attributes
        local w, h = self.rect.width, self.rect.height
        local th = math.max(0, math.min(a.title_height or 24, h))
        local size = math.min(18, math.max(10, th - 6))
        if th < 12 or w < size * 3 + 24 then
            return {}
        end
        local gap = 6
        local y = math.max(0, (th - size) / 2)
        local x = math.max(4, w - 8 - size * 3 - gap * 2)
        return {
            { kind = "minimize", x = x, y = y, width = size, height = size },
            { kind = "maximize", x = x + size + gap, y = y, width = size, height = size },
            { kind = "close", x = x + (size + gap) * 2, y = y, width = size, height = size },
        }
    end

    local function sorted_windows(event)
        local list = {}
        for _, window in ipairs(event.windows or {}) do
            if window_workspace(window) == current_workspace then
                list[#list + 1] = window
            end
        end
        table.sort(list, function(a, b)
            if a.z ~= b.z then
                return a.z > b.z
            end
            return a.id > b.id
        end)
        return list
    end

    local function focused_window(event)
        for _, window in ipairs(sorted_windows(event)) do
            if window.visible and not window_minimized(window) then
                return window
            end
        end
        return nil
    end

    local function switch_workspace(event, target)
        if target < 1 or target > workspace_limit then
            return { consume = true }
        end
        current_workspace = target
        local actions = {}
        for _, window in ipairs(event.windows or {}) do
            actions[#actions + 1] = {
                id = window.id,
                visible = window_workspace(window) == target and not window_minimized(window),
            }
        end
        local top = nil
        for _, window in ipairs(sorted_windows(event)) do
            if not window_minimized(window) then
                top = window
                break
            end
        end
        if top then
            actions[#actions + 1] = { id = top.id, visible = true, focus = true, raise = true }
        else
            -- Focus the root so a hidden client does not keep keyboard focus.
            actions[#actions + 1] = { id = 0, focus = true }
        end
        return { consume = true, windows = actions }
    end

    local function cycle_windows(event, step)
        local list = sorted_windows(event)
        if #list == 0 then
            return { consume = true }
        end
        local index = 1
        for position, window in ipairs(list) do
            if window.focused then
                index = (position - 1 + step) % #list + 1
                break
            end
        end
        local target = list[index]
        return {
            consume = true,
            windows = { {
                id = target.id,
                visible = true,
                focus = true,
                raise = true,
                set = { minimized = false },
            } },
        }
    end

    local function toggle_maximize(event, target)
        target = target or focused_window(event)
        if target == nil then
            return { consume = true }
        end
        local id = target.id
        local action = { id = id, visible = true, focus = true, raise = true }
        if window_maximized(target) then
            local restored = parse_rect(window_attribute(target, "restore_rect", ""))
            if restored then
                action.rect = restored
            end
            action.set = { maximized = false, restore_rect = "" }
        else
            local top = config.panel.height + config.layout.gap
            action.rect = {
                x = 0,
                y = top,
                width = event.screen.width,
                height = math.max(48, event.screen.height - top - config.layout.gap),
            }
            action.set = { maximized = true, restore_rect = format_rect(target.rect) }
        end
        return { consume = true, windows = { action } }
    end

    local function minimize_window(event, target)
        target = target or focused_window(event)
        if target == nil then
            return { consume = true }
        end
        local actions = { {
            id = target.id,
            visible = false,
            set = { minimized = true },
        } }
        local next_window = nil
        for _, window in ipairs(sorted_windows(event)) do
            if window.id ~= target.id and window.visible and not window_minimized(window) then
                next_window = window
                break
            end
        end
        if next_window then
            actions[#actions + 1] = {
                id = next_window.id,
                visible = true,
                focus = true,
                raise = true,
            }
        else
            actions[#actions + 1] = { id = 0, focus = true }
        end
        return { consume = true, windows = actions }
    end

    -- Workspace switcher is an ordinary Lua UI object inside the panel. Its
    -- draw and click use the same slot math, so there is no Rust-side widget.
    wm.type("workspace-bar", {
        attributes = {
            { name = "count", kind = "int", default = 9 },
            { name = "active_color", kind = "color", default = "#89b4fa" },
            { name = "inactive_color", kind = "color", default = "#313244" },
            { name = "foreground", kind = "color", default = "#11111b" },
            { name = "font_size", kind = "float", default = 12 },
        },
        draw = function(self, ctx)
            local a = self.attributes
            local count = math.max(1, math.floor(a.count or 9))
            local w, h = self.rect.width, self.rect.height
            local slot = w / count
            local size = a.font_size or 12
            local cmds = {}
            for index = 1, count do
                local active = index == current_workspace
                cmds[#cmds + 1] = {
                    x = (index - 1) * slot + 2,
                    y = 2,
                    width = math.max(1, slot - 4),
                    height = math.max(1, h - 4),
                    color = active and (a.active_color or "#89b4fa") or (a.inactive_color or "#313244"),
                    z = 0,
                }
                cmds[#cmds + 1] = {
                    text = tostring(index),
                    x = (index - 1) * slot + slot / 2 - 4,
                    y = math.max(0, (h - size) / 2),
                    size = size,
                    color = a.foreground or "#11111b",
                    z = 1,
                }
            end
            return cmds
        end,
        on_click = function(self, event)
            local count = math.max(1, math.floor(self.attributes.count or 9))
            local slot = math.floor(event.local_x / (self.rect.width / count)) + 1
            slot = math.max(1, math.min(count, slot))
            return switch_workspace(event, slot)
        end,
    })

    wm.behavior("window", {
        draw = function(self)
            local a = self.attributes
            local w, h = self.rect.width, self.rect.height
            local th = math.max(0, math.min(a.title_height or 24, h))
            local cmds = {}
            local bg = a.background
            if bg and bg ~= "#00000000" then
                cmds[#cmds + 1] = {
                    x = 0,
                    y = 0,
                    width = w,
                    height = h,
                    color = bg,
                    z = 0,
                }
            end
            cmds[#cmds + 1] = {
                texture = true,
                x = 0,
                y = 0,
                width = w,
                height = h,
                tint = "#ffffff",
                z = 1,
            }
            if th > 0 then
                cmds[#cmds + 1] = {
                    x = 0,
                    y = 0,
                    width = w,
                    height = th,
                    color = a.title_background or "#1e1e2e",
                    z = 2,
                }
                local label = a.app_id
                if label == nil or label == "" then
                    label = a.title
                end
                if label == nil or label == "" then
                    label = "Window"
                end
                local size = math.min(14, math.max(1, th - 4))
                cmds[#cmds + 1] = {
                    text = label,
                    x = 8,
                    y = math.max(0, (th - size) / 2),
                    size = size,
                    color = a.title_color or "#cdd6f4",
                    z = 3,
                }
                local glyphs = {
                    minimize = "-",
                    maximize = "[]",
                    close = "x",
                }
                local accents = {
                    minimize = "#f9e2af",
                    maximize = "#a6e3a1",
                    close = "#f38ba8",
                }
                for _, button in ipairs(window_buttons(self)) do
                    local fill = self.focused and accents[button.kind] or "#6c7086"
                    cmds[#cmds + 1] = {
                        x = button.x,
                        y = button.y,
                        width = button.width,
                        height = button.height,
                        color = fill,
                        z = 5,
                    }
                    local glyph_size = math.max(1, button.height - 6)
                    cmds[#cmds + 1] = {
                        text = glyphs[button.kind],
                        x = button.x + (button.width - glyph_size) / 2,
                        y = button.y + (button.height - glyph_size) / 2,
                        size = glyph_size,
                        color = "#11111b",
                        z = 6,
                    }
                end
            end
            local color = a.border_color or "#45475a"
            local bw = a.border_width or 0
            if self.focused then
                color = a.focus_border or "#89b4fa"
                bw = a.focus_width or 2
            end
            bw = math.max(0, math.min(bw, math.min(w, h) / 2))
            if bw > 0 then
                cmds[#cmds + 1] = { x = 0, y = 0, width = w, height = bw, color = color, z = 4 }
                cmds[#cmds + 1] = { x = 0, y = h - bw, width = w, height = bw, color = color, z = 4 }
                cmds[#cmds + 1] = { x = 0, y = 0, width = bw, height = h, color = color, z = 4 }
                cmds[#cmds + 1] = { x = w - bw, y = 0, width = bw, height = h, color = color, z = 4 }
            end
            return cmds
        end,
        on_window_open = function(self, event)
            return {
                rect = { x = 100, y = 100, width = 800, height = 600 },
                focus = true,
                raise = true,
                set = {
                    workspace = current_workspace,
                    minimized = false,
                    maximized = false,
                    restore_rect = "",
                },
                windows = { { id = self.id, visible = true } },
            }
        end,
        on_window_restore = function(self, event)
            local visible = window_workspace(self) == current_workspace and not window_minimized(self)
            local actions = { { id = self.id, visible = visible } }
            if not visible and self.focused then
                local next_window = nil
                for _, window in ipairs(sorted_windows(event)) do
                    if window.id ~= self.id and window.visible and not window_minimized(window) then
                        next_window = window
                        break
                    end
                end
                actions[#actions + 1] = next_window
                    and { id = next_window.id, focus = true, raise = true }
                    or { id = 0, focus = true }
            end
            return { windows = actions }
        end,
        -- Client-initiated minimize (e.g. X11 WM_CHANGE_STATE). Policy lives
        -- here, not in Rust: reuse the same action as Alt+F9 / titlebar.
        on_window_minimize_request = function(self, event)
            return minimize_window(event, self)
        end,
        on_pointer_down = function(self, event)
            local a = self.attributes
            local r = self.rect
            local x, y = event.local_x, event.local_y
            local grip = math.max(6, math.min(a.resize_grip or 16, r.width / 4, r.height / 4))
            local left = x < grip
            local right = (not left) and x >= r.width - grip
            local bottom = y >= r.height - grip
            local title = math.max(0, math.min(a.title_height or 24, r.height))

            for _, button in ipairs(window_buttons(self)) do
                if x >= button.x and x < button.x + button.width
                    and y >= button.y and y < button.y + button.height then
                    window_drag = nil
                    if button.kind == "minimize" then
                        return minimize_window(event, self)
                    elseif button.kind == "maximize" then
                        return toggle_maximize(event, self)
                    end
                    return { consume = true, windows = { { id = self.id, close = true } } }
                end
            end

            if left or right or bottom then
                window_drag = {
                    id = self.id,
                    mode = "resize",
                    left = left,
                    right = right,
                    bottom = bottom,
                    start_x = event.x,
                    start_y = event.y,
                    rect = r,
                }
                return { consume = true, capture = true, focus = true, raise = true }
            end
            if title > 0 and y < title then
                window_drag = {
                    id = self.id,
                    mode = "move",
                    start_x = event.x,
                    start_y = event.y,
                    rect = r,
                }
                return { consume = true, capture = true, focus = true, raise = true }
            end
            -- Client content: focus/raise, but let the press reach the surface.
            return { focus = true, raise = true }
        end,
        on_pointer_move = function(self, event)
            local d = window_drag
            if d == nil or d.id ~= self.id then
                return false
            end
            local r = d.rect
            local dx = event.x - d.start_x
            local dy = event.y - d.start_y
            local x, y, w, h = r.x, r.y, r.width, r.height
            if d.mode == "move" then
                x = math.max(0, math.min(r.x + dx, event.screen.width - w))
                y = math.max(0, math.min(r.y + dy, event.screen.height - h))
            else
                if d.left then
                    w = math.max(64, r.width - dx)
                    x = r.x + r.width - w
                elseif d.right then
                    w = math.max(64, r.width + dx)
                end
                if d.bottom then
                    h = math.max(48, r.height + dy)
                end
            end
            return {
                consume = true,
                rect = { x = x, y = y, width = w, height = h },
            }
        end,
        on_pointer_up = function(self, event)
            if window_drag ~= nil and window_drag.id == self.id then
                window_drag = nil
                return { consume = true }
            end
            return false
        end,
    })

    wm.behavior("popup", {
        draw = function(self)
            local a = self.attributes
            local w, h = self.rect.width, self.rect.height
            local cmds = {
                { texture = true, x = 0, y = 0, width = w, height = h, tint = "#ffffff", z = 0 },
            }
            local bw = a.border_width or 0
            if bw > 0 then
                local color = a.border_color or "#89b4fa"
                cmds[#cmds + 1] = { x = 0, y = 0, width = w, height = bw, color = color, z = 1 }
                cmds[#cmds + 1] = { x = 0, y = h - bw, width = w, height = bw, color = color, z = 1 }
                cmds[#cmds + 1] = { x = 0, y = 0, width = bw, height = h, color = color, z = 1 }
                cmds[#cmds + 1] = { x = w - bw, y = 0, width = bw, height = h, color = color, z = 1 }
            end
            return cmds
        end,
    })

    -- Window-manager shortcuts are global policy: they must work with no
    -- focused client. Alt+1..9 switches workspaces, Alt+Tab cycles the stack,
    -- Alt+F10 toggles maximize, Alt+F9 minimizes, Alt+F4 closes.
    wm.global({
        on_key_down = function(event)
            if not event.alt then
                return false
            end
            local key = event.key
            if key >= 2 and key <= 10 then
                return switch_workspace(event, key - 1)
            end
            if key == 15 then
                return cycle_windows(event, event.shift and -1 or 1)
            end
            if key == 62 then
                local target = focused_window(event)
                if target then
                    return { consume = true, windows = { { id = target.id, close = true } } }
                end
                return false
            end
            if key == 68 then
                return toggle_maximize(event)
            end
            if key == 67 then
                return minimize_window(event)
            end
            return false
        end,
    })

    wm.style("theme", "panel", {
        background = config.panel.background,
        foreground = config.panel.foreground,
        thickness = config.panel.height,
    })
    -- Logical-pixel resize band around left/right/bottom window edges.
    -- Increase if corners are hard to hit on a high-DPI display.
    wm.style("theme", "window", {
        resize_grip = 16,
        focus_border = config.focus.border,
        focus_width = config.focus.width,
    })
    wm.style("theme", "text", {
        color = config.panel.foreground,
        size = 16,
    })
    wm.style("theme", ".panel-title", {
        color = config.panel.foreground,
        size = 16,
    })
    wm.style("theme", "button", {
        background = "#313244",
        foreground = "#cdd6f4",
        border_color = "#45475a",
        border_width = 1,
    })
    wm.style("theme", ".badge", {
        background = "#89b4fa",
        color = "#11111b",
        size = 12,
    })

    local panel = wm.spawn("panel", nil, {
        name = "panel",
        z = 1000,
        rect = {
            x = 0,
            y = 0,
            width = config.desktop.width,
            height = config.panel.height,
        },
        attributes = {
            thickness = config.panel.height,
            edge = "top",
        },
    })

    wm.spawn("text", panel, {
        name = "panel-title",
        classes = { "panel-title" },
        z = 1001,
        rect = { x = 8, y = 8, width = 320, height = 20 },
        attributes = {
            content = config.name,
            size = 16,
            color = config.panel.foreground,
        },
    })

    wm.spawn("workspace-bar", panel, {
        name = "workspaces",
        z = 1001,
        rect = { x = 340, y = 2, width = 252, height = config.panel.height - 4 },
        attributes = {
            count = workspace_limit,
            active_color = config.focus.border,
            inactive_color = "#313244",
            foreground = "#11111b",
            font_size = 12,
        },
    })

    wm.spawn("button", panel, {
        name = "menu",
        z = 1001,
        rect = {
            x = config.desktop.width - 208,
            y = 4,
            width = 200,
            height = 24,
        },
        attributes = {
            label = "Menu",
            background = "#313244",
            foreground = "#cdd6f4",
        },
        -- Per-object override: wins over a type-level handler.
        on_click = function(self, event)
            local next_color = "#a6e3a1"
            if self.attributes.background == next_color then
                next_color = "#313244"
            end
            return { consume = true, set = { background = next_color } }
        end,
    })

    wm.spawn("badge", nil, {
        name = "badge",
        classes = { "badge" },
        rect = {
            x = 8,
            y = config.panel.height + 8,
            width = 96,
            height = 20,
        },
        attributes = {
            label = "Lua UI",
        },
    })
end

-- Rules are keyed by the object's type name. Unbound top-level nodes report
-- "root"; every other type comes from the inspector registry, so custom Lua or
-- Rust types can be added to this table without touching the Rust bridge.
local layout_rules = {}

-- Layer-shell exclusive zones are policy, so the reservation lives here rather
-- than in Rust. Each layer with `exclusive_zone > 0` reserves its edge (explicit
-- `exclusive_edge`, or the edge implied by its anchors) plus the matching margin.
local function layer_insets(objects)
    local inset = { top = 0, bottom = 0, left = 0, right = 0 }
    local edges = { "top", "bottom", "left", "right" }
    local function reserved_edge(attributes)
        local explicit = attributes.exclusive_edge or ""
        for _, edge in ipairs(edges) do
            if explicit == edge then
                return edge
            end
        end
        local anchors = attributes.anchors or ""
        local present = {}
        local count = 0
        local only = nil
        for edge in string.gmatch(anchors, "[^|]+") do
            present[edge] = true
            count = count + 1
            only = edge
        end
        if count == 1 then
            return only
        end
        if count == 3 then
            for _, edge in ipairs(edges) do
                if not present[edge] then
                    return edge
                end
            end
        end
        return nil
    end
    for _, object in ipairs(objects) do
        if object.type == "layer" and object.visible then
            local zone = tonumber(object.attributes.exclusive_zone or 0) or 0
            if zone > 0 then
                local edge = reserved_edge(object.attributes)
                if edge then
                    local margin = tonumber(object.attributes["margin_" .. edge] or 0) or 0
                    inset[edge] = math.max(inset[edge], zone + margin)
                end
            end
        end
    end
    return inset
end

local function window_frame(ctx)
    local inset = layer_insets(ctx.objects)
    local gap = config.layout.gap
    local top = math.max(config.panel.height, inset.top) + gap
    local bottom = ctx.height - inset.bottom
    local left = inset.left
    local right = ctx.width - inset.right
    return {
        x = left,
        y = top,
        width = math.max(0, right - left),
        height = math.max(48, bottom - top - gap),
    }
end

layout_rules.root = function(object, ctx)
    return rect(object, 0, 0, ctx.width, ctx.height)
end

layout_rules.panel = function(object, ctx)
    local thickness = object.attributes.thickness or config.panel.height
    local edge = object.attributes.edge or "top"
    if edge == "bottom" then
        return rect(object, 0, ctx.height - thickness, ctx.width, thickness)
    elseif edge == "left" then
        return rect(object, 0, 0, thickness, ctx.height)
    elseif edge == "right" then
        return rect(object, ctx.width - thickness, 0, thickness, ctx.height)
    end
    return rect(object, 0, 0, ctx.width, thickness)
end

layout_rules.text = function(object, ctx)
    return rect(object, 8, 8, math.min(320, ctx.width / 2), 20)
end

layout_rules.button = function(object, ctx)
    return rect(object, math.max(0, ctx.width - 208), 4, 200, 24)
end

layout_rules.badge = function(object, ctx)
    return rect(object, 8, config.panel.height + 8, 96, 20)
end

layout_rules["workspace-bar"] = function(object, ctx)
    local width = math.min(252, math.max(0, ctx.width - 560))
    return rect(object, 340, 2, width, math.max(0, config.panel.height - 4))
end

layout_rules.window = function(object, ctx)
    if object.attributes.maximized then
        local frame = window_frame(ctx)
        return rect(object, frame.x, frame.y, frame.width, frame.height)
    end
    if config.layout.window_mode == "tile" then
        -- Collected and placed as a group by `layout` below.
        return nil
    end
    local current = object.rect
    return rect(object, current.x, current.y, current.width, current.height)
end

local function tile_windows(windows, ctx)
    local result = {}
    local count = #windows
    if count == 0 then
        return result
    end
    local frame = window_frame(ctx)
    local gap = config.layout.gap
    local width = (frame.width - gap * (count + 1)) / count
    for index, object in ipairs(windows) do
        table.insert(result, rect(
            object,
            frame.x + gap + (index - 1) * (width + gap),
            frame.y,
            width,
            frame.height
        ))
    end
    return result
end

function layout(ctx)
    local result = {}
    local windows = {}
    local panel_thickness = config.panel.height

    for _, object in ipairs(ctx.objects) do
        local rule = layout_rules[object.type]
        if rule then
            local placed = rule(object, ctx)
            if placed then
                table.insert(result, placed)
            end
            if object.type == "panel" then
                panel_thickness = object.attributes.thickness or config.panel.height
            elseif object.type == "window" then
                if object.visible and not object.attributes.maximized then
                    table.insert(windows, object)
                end
            end
        end
    end

    if config.layout.window_mode == "tile" then
        for _, placed in ipairs(tile_windows(windows, ctx)) do
            table.insert(result, placed)
        end
    end

    return result
end
