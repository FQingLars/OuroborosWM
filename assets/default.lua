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
        background = "#0c0c14",
        -- `wm.image` name drawn full-screen under every object. The image is
        -- declared as `builtin:wallpaper` in `ui()` below, so the shipped
        -- config needs no external files.
        wallpaper = "wallpaper",
    },
    panel = {
        -- 36 px leaves room for a two-line clock and 28 px pills without
        -- crowding the titlebar rhythm of client windows.
        height = 36,
        -- Kept as the flat fallback under `background_gradient`; the theme
        -- rule below ramps it and draws a 1 px border.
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

local function place(object, slot)
    return rect(object, slot.x, slot.y, slot.width, slot.height)
end

-- Panel geometry is policy: every child gets its slot from `panel_slots`, so
-- the menu, workspace bar, title, window list and clock never overlap at 1920
-- or on narrower outputs. A widget that does not fit gets a zero-width slot
-- and draws nothing instead of covering its neighbour.
local panel_metrics = {
    padding = 8,
    menu_width = 80,
    workspace_slot = 26,
    workspace_count = 9,
    clock_width = 84,
    title_width = 170,
    taskbar_min_width = 120,
    gap = 10,
}

local function panel_slots(width)
    local m = panel_metrics
    local height = config.panel.height
    local inner = math.max(0, height - 8)
    local menu = { x = m.padding, y = 4, width = m.menu_width, height = inner }

    local workspace_x = menu.x + menu.width + m.gap
    local clock_space = m.clock_width + m.padding
    local workspace_width = math.min(
        m.workspace_slot * m.workspace_count,
        math.max(0, width - workspace_x - clock_space - m.padding)
    )
    local workspaces = {
        x = workspace_x,
        y = 4,
        width = workspace_width,
        height = inner,
    }

    local clock_x = math.max(workspace_x + workspace_width + m.gap, width - clock_space)
    local clock = { x = clock_x, y = 4, width = m.clock_width, height = inner }

    -- The panel title is baseline-aligned with the rest of the bar: its rect
    -- is 22 px tall and the generic text renderer insets the glyphs by 4 px.
    local title_x = workspace_x + workspace_width + m.gap
    local title_width = math.min(m.title_width, math.max(0, clock_x - m.padding - title_x))
    local title = { x = title_x, y = 7, width = title_width, height = 22 }

    local taskbar_x = title_x + title_width
    if title_width > 0 then
        taskbar_x = taskbar_x + m.gap
    end
    local taskbar_width = math.max(0, clock_x - m.padding - taskbar_x)
    if taskbar_width < m.taskbar_min_width then
        taskbar_width = 0
    end
    local taskbar = { x = taskbar_x, y = 4, width = taskbar_width, height = inner }

    return {
        menu = menu,
        workspaces = workspaces,
        title = title,
        taskbar = taskbar,
        clock = clock,
    }
end

-- Launcher allowlist. `wm.exec` can only run names declared here with
-- `wm.command`; there is no shell and no string interpolation. Edit the argv
-- lists for your system (common alternatives: alacritty/foot, nautilus/
-- dolphin/pcmanfm, chromium/firefox).
local launcher_commands = {
    { label = "Terminal", command = "terminal", argv = { "kitty" }, icon = "icon-terminal" },
    { label = "Files", command = "files", argv = { "thunar" }, icon = "icon-files" },
    { label = "Browser", command = "browser", argv = { "firefox" }, icon = "icon-browser" },
}

-- Launcher modal geometry, shared by draw, hit-testing and layout. The card
-- is centered in the output instead of hanging under the menu button: at
-- 1920x1080 it becomes a 440x320 modal, and narrower outputs clamp it.
local launcher_metrics = {
    padding = 20,
    width = 440,
    height = 320,
    gap = 16,
    title_height = 58,
    footer_height = 24,
    item_height = 150,
    icon_size = 36,
}

local function launcher_rect(width, height)
    width = width or config.desktop.width
    height = height or config.desktop.height
    local card_width = math.min(launcher_metrics.width, math.max(200, width - 48))
    local card_height = math.min(launcher_metrics.height, math.max(160, height - 64))
    return {
        x = (width - card_width) / 2,
        -- Sit a hair above the optical center so the card reads as attached
        -- to the workspace instead of floating over it.
        y = math.max(0, (height - card_height) / 2 - 8),
        width = card_width,
        height = card_height,
    }
end

-- Declarative UI. The Rust core only creates the root; every visible shell
-- object below is an ordinary tree node on the same API as client windows.
-- `ui()` is called by the UI loader and never by the layout engine.
function ui()
    -- Launcher allowlist: the only programs `wm.exec` may start. Handlers pass
    -- the declared name, never a string, so no shell or argv injection exists.
    for _, entry in ipairs(launcher_commands) do
        wm.command(entry.command, entry.argv)
    end

    -- Wall-clock label for the panel clock. It lives in a Lua upvalue instead
    -- of an attribute so the one-second timer never writes user.json.
    local clock_label = "--:--"
    local clock_date = ""
    -- Item geometry from the last taskbar/launcher draw, reused by hit tests.
    local taskbar_items = {}
    local launcher_items = {}
    -- Hover state is shared between the widgets and the objects under them.
    -- Pointer-move events are the only hover signal the engine exposes (there
    -- is no pointer-leave), so every handler that can receive a move resets
    -- the others: moving from a pill into the clock, the desktop or a client
    -- window clears the highlight instead of leaving it stuck.
    local taskbar_hover = nil
    local launcher_hover = nil
    local launcher_pressed = nil
    local launcher_open = false
    local launcher_id = nil

    -- One-shot startup animation: the badge slides in during the first quarter
    -- second, then `stop = true` lets the compositor go idle again.
    local badge_slide_ms = 0
    local badge_start_x = -108
    local badge_target_x = 16
    local badge_duration_ms = 260

    -- Built-in PNG icons and the wallpaper are embedded in the binary as
    -- `builtin:<name>` images, so the shipped config stays self-contained.
    wm.image("wallpaper", "builtin:wallpaper")
    wm.image("icon-terminal", "builtin:icon-terminal")
    wm.image("icon-files", "builtin:icon-files")
    wm.image("icon-browser", "builtin:icon-browser")

    -- The generic renderer supports `background_gradient`, but taskbar and
    -- launcher draw their own commands. These helpers emit a handful of flat
    -- strips that read as a vertical ramp without a new shader or per-cell
    -- vertex buffers.
    local function color_channels(hex)
        hex = tostring(hex or "#000000"):gsub("#", "")
        return tonumber(hex:sub(1, 2), 16) or 0,
            tonumber(hex:sub(3, 4), 16) or 0,
            tonumber(hex:sub(5, 6), 16) or 0
    end

    local function mix_color(top, bottom, t)
        local tr, tg, tb = color_channels(top)
        local br, bg, bb = color_channels(bottom)
        local function channel(a, b)
            return math.floor(a + (b - a) * t + 0.5)
        end
        return string.format(
            "#%02x%02x%02x",
            channel(tr, br),
            channel(tg, bg),
            channel(tb, bb)
        )
    end

    -- Replaces the alpha channel of a hex colour. Draw commands accept
    -- `#rrggbbaa`, so translucent accents/highlights need no extra material.
    local function with_alpha(hex, alpha)
        hex = tostring(hex or "#ffffff"):gsub("#", "")
        local value = math.floor(math.max(0, math.min(1, alpha)) * 255 + 0.5)
        return "#" .. hex:sub(1, 6) .. string.format("%02x", value)
    end

    local function gradient_rects(x, y, width, height, top, bottom, z, steps)
        steps = math.max(1, steps or 10)
        local cmds = {}
        if width <= 0 or height <= 0 then
            return cmds
        end
        local band = height / steps
        for index = 0, steps - 1 do
            cmds[#cmds + 1] = {
                x = x,
                y = y + band * index,
                -- Half-pixel overlap hides seams between strips.
                width = width,
                height = band + 0.5,
                color = mix_color(top, bottom, index / math.max(1, steps - 1)),
                z = z,
            }
        end
        return cmds
    end

    local function push_quad(cmds, x, y, width, height, color, z)
        if width > 0 and height > 0 then
            cmds[#cmds + 1] = {
                x = x,
                y = y,
                width = width,
                height = height,
                color = color,
                z = z or 0,
            }
        end
    end

    -- No rounded-rect shader exists, so pills are a plus-shaped stack of three
    -- quads: the short middle rect plus two wider bands inset from the corners.
    -- At a 22-28 px height the notch reads as a 4-6 px radius.
    local function push_pill(cmds, x, y, width, height, color, z)
        local radius = math.min(height / 2, math.max(3, height / 5))
        if width <= radius * 2 then
            push_quad(cmds, x, y, width, height, color, z)
            return
        end
        push_quad(cmds, x + radius, y, width - radius * 2, height, color, z)
        push_quad(cmds, x, y + radius, width, height - radius * 2, color, z)
    end

    -- Same trick with an explicit small radius for cards and menus. A pill
    -- radius would scale with height, which turns a 150 px card into a cross.
    local function push_rounded(cmds, x, y, width, height, radius, color, z)
        radius = math.max(0, math.min(radius, width / 2, height / 2))
        if radius <= 0 then
            push_quad(cmds, x, y, width, height, color, z)
            return
        end
        push_quad(cmds, x + radius, y, width - radius * 2, height, color, z)
        push_quad(cmds, x, y + radius, width, height - radius * 2, color, z)
    end

    -- App accents for taskbar dots and the titlebar marker. Without a protocol
    -- icon channel the only stable per-app signal is `app_id`; hashing it into
    -- a small palette keeps the same app the same colour across windows.
    local accent_palette = {
        "#89b4fa",
        "#a6e3a1",
        "#fab387",
        "#f5c2e7",
        "#94e2d5",
        "#f9e2af",
        "#b4befe",
        "#f38ba8",
        "#74c7ec",
    }

    local function app_accent(attributes, fallback)
        local key = tostring((attributes and attributes.app_id) or fallback or "window")
        local hash = 0
        for index = 1, #key do
            hash = (hash * 31 + key:byte(index)) % 1000003
        end
        return accent_palette[hash % #accent_palette + 1]
    end

    local function approximate_text_width(text, size)
        return math.max(0, #tostring(text or "")) * size * 0.6
    end

    wm.type("badge", {
        attributes = {
            { name = "label", kind = "string", default = "badge" },
            { name = "background", kind = "color", default = "#313244" },
        },
        -- Type-level draw: coordinates are local to the object rect. Built-in
        -- rectangle/text commands go through the same Vulkan scene renderer.
        draw = function(self, ctx)
            local a = self.attributes
            local w, h = self.rect.width, self.rect.height
            local cmds = {}
            -- A soft two-step shadow keeps the desktop demo chip from looking
            -- pasted onto the wallpaper.
            push_quad(cmds, 2, 3, w, h, "#00000040", -2)
            push_quad(cmds, 1, 1, w, h, "#0000002a", -1)
            push_pill(cmds, 0, 0, w, h, a.background or "#89b4fa", 0)
            push_quad(cmds, w / 2, 0, w / 2, 1, "#ffffff30", 1)
            push_quad(cmds, 10, h / 2 - 2, 4, 4, "#11111b", 1)
            cmds[#cmds + 1] = {
                text = a.label or "badge",
                x = 20,
                y = math.max(0, (h - 12) / 2),
                size = 11,
                color = "#11111b",
                z = 1,
            }
            return cmds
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
    --
    -- Double-click-to-maximize is not expressible here: pointer events carry no
    -- timestamp/click-count, so two slow clicks cannot be told apart from a
    -- double click. The titlebar button and Alt+F10 are the supported paths.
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

    -- Dismissal is an ordinary visibility action; the launcher is a scene
    -- object, not a Rust popup, so Lua owns when it is shown.
    local function close_launcher(windows)
        windows = windows or {}
        launcher_hover = nil
        launcher_pressed = nil
        if launcher_open and launcher_id ~= nil then
            launcher_open = false
            windows[#windows + 1] = { id = launcher_id, visible = false }
        end
        return windows
    end

    local function dismiss_launcher(result)
        if result == nil then
            return nil
        end
        result.windows = close_launcher(result.windows)
        return result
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
        return { consume = true, windows = close_launcher(actions) }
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

    -- Window rules are plain data. Known dialogs/utilities open as small
    -- centered windows; everything else cascades from the top-left. Add your
    -- own app_id/name/title fragments here instead of editing Rust.
    local floating_apps = {
        "pavucontrol",
        "nm-connection-editor",
        "blueman-manager",
        "lxappearance",
        "xarchiver",
        "file-roller",
    }
    local floating_titles = {
        "open file",
        "save as",
        "preferences",
        "properties",
        "confirm",
    }

    local function window_label(window)
        local a = window.attributes or {}
        if a.title ~= nil and a.title ~= "" then
            return a.title
        end
        if a.app_id ~= nil and a.app_id ~= "" then
            return a.app_id
        end
        if window.name ~= nil and window.name ~= "" then
            return window.name
        end
        return "window"
    end

    local function window_floats(window)
        local a = window.attributes or {}
        local app_id = string.lower(tostring(a.app_id or ""))
        local title = string.lower(tostring(a.title or ""))
        local name = string.lower(tostring(window.name or ""))
        local identity = app_id .. " " .. name
        for _, pattern in ipairs(floating_apps) do
            if string.find(identity, pattern, 1, true) then
                return true
            end
        end
        for _, pattern in ipairs(floating_titles) do
            if string.find(title, pattern, 1, true) then
                return true
            end
        end
        return false
    end

    local function screen_of(event)
        local screen = event.screen or {}
        return {
            width = screen.width or config.desktop.width,
            height = screen.height or config.desktop.height,
        }
    end

    local function place_window(event, window)
        local screen = screen_of(event)
        local top = config.panel.height
        local available_height = math.max(120, screen.height - top)
        if window_floats(window) then
            local width = math.min(520, math.max(240, screen.width - 160))
            local height = math.min(380, math.max(160, available_height - 120))
            return {
                x = math.max(0, (screen.width - width) / 2),
                y = top + math.max(0, (available_height - height) / 2),
                width = width,
                height = height,
            }
        end
        -- Classic cascade. `event.windows` includes the new window, so the
        -- first tile starts at (100, 100) and later ones step by 28 px. The
        -- 64 px offset is chosen so the 36 px panel still lands the first
        -- window at the same comfortable y as before.
        local count = math.max(0, #(event.windows or {}) - 1)
        local offset = (count % 8) * 28
        local width = math.min(800, math.max(320, screen.width - 80))
        local height = math.min(600, math.max(200, available_height - 48))
        return {
            x = math.min(100 + offset, math.max(0, screen.width - width)),
            y = math.min(top + 64 + offset, math.max(top, screen.height - height)),
            width = width,
            height = height,
        }
    end

    local function window_on_screen(rect, event)
        local screen = screen_of(event)
        return rect.x + rect.width > 0
            and rect.x < screen.width
            and rect.y + rect.height > config.panel.height
            and rect.y < screen.height
    end

    -- Byte-safe truncation for panel labels; `utf8` may be absent in a reduced
    -- sandbox, so fall back to byte length.
    local function text_length(text)
        if type(utf8) == "table" then
            local length = utf8.len(text)
            if length ~= nil then
                return length
            end
        end
        return #text
    end

    local function fit_text(text, width, size)
        text = tostring(text or "")
        local limit = math.max(1, math.floor(width / math.max(1, size * 0.6)))
        if text_length(text) <= limit then
            return text
        end
        local cut = limit + 1
        if type(utf8) == "table" then
            cut = utf8.offset(text, limit + 1) or (#text + 1)
        end
        return string.sub(text, 1, cut - 1) .. "..."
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
                local pill_width = math.max(1, slot - 4)
                local pill_x = (index - 1) * slot + 2
                local pill_y = 3
                local pill_height = math.max(1, h - 6)
                if active then
                    push_pill(
                        cmds,
                        pill_x,
                        pill_y,
                        pill_width,
                        pill_height,
                        a.active_color or "#89b4fa",
                        0
                    )
                    -- A 1 px top highlight gives the filled pill a little depth
                    -- without another shader.
                    push_quad(
                        cmds,
                        pill_x + 3,
                        pill_y,
                        math.max(0, pill_width - 6),
                        1,
                        "#ffffff40",
                        1
                    )
                else
                    push_pill(
                        cmds,
                        pill_x,
                        pill_y,
                        pill_width,
                        pill_height,
                        a.inactive_color or "#262636",
                        0
                    )
                end
                local label = tostring(index)
                cmds[#cmds + 1] = {
                    text = label,
                    x = pill_x + (pill_width - size * 0.6) / 2,
                    y = math.max(0, (h - size) / 2),
                    size = size,
                    color = active and (a.foreground or "#11111b") or "#8a8fa8",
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

    -- Panel clock: the one-second `on_timer` formats `event.time` (local wall
    -- clock from the compositor) into a label held in a Lua upvalue. `os` is
    -- not available in the sandbox, so no date library is used here. The same
    -- tick also formats the small date line, so no extra timer wakes the
    -- compositor.
    local month_names = {
        "Jan", "Feb", "Mar", "Apr", "May", "Jun",
        "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    }

    wm.type("clock", {
        attributes = {
            { name = "foreground", kind = "color", default = "#cdd6f4" },
            { name = "font_size", kind = "float", default = 14 },
            { name = "date_color", kind = "color", default = "#7f849c" },
            { name = "hour12", kind = "bool", default = false },
        },
        timer_interval = 1000,
        on_timer = function(self, event)
            local now = event.time
            if now == nil then
                return false
            end
            local hour, minute = now.hour, now.minute
            if self.attributes.hour12 then
                local suffix = "AM"
                if hour >= 12 then
                    suffix = "PM"
                end
                hour = hour % 12
                if hour == 0 then
                    hour = 12
                end
                clock_label = string.format("%d:%02d %s", hour, minute, suffix)
            else
                clock_label = string.format("%02d:%02d", hour, minute)
            end
            local month = month_names[math.max(1, math.min(12, now.month or 1))]
            clock_date = string.format("%d %s", now.day or 1, month)
            return true
        end,
        draw = function(self)
            local a = self.attributes
            local size = a.font_size or 14
            local width = self.rect.width
            if width < 20 then
                return {}
            end
            local label_width = approximate_text_width(clock_label, size)
            local cmds = {
                {
                    text = clock_label,
                    x = math.max(0, width - label_width - 2),
                    y = math.max(0, (self.rect.height - size) / 2 - 4),
                    size = size,
                    color = a.foreground or "#cdd6f4",
                },
            }
            if clock_date ~= "" and self.rect.height >= 20 then
                local date_size = math.max(8, size - 5)
                cmds[#cmds + 1] = {
                    text = clock_date,
                    x = math.max(0, width - approximate_text_width(clock_date, date_size) - 2),
                    y = math.max(0, (self.rect.height + size) / 2 - 3),
                    size = date_size,
                    color = a.date_color or "#7f849c",
                    z = 1,
                }
            end
            return cmds
        end,
    })

    -- Window list: draw reads `ctx.windows` (already visible-only) and stores
    -- item rects for the next click. Each pill carries an app accent dot and a
    -- focused window gets a brighter fill plus a hairline. Hover comes from
    -- pointer-move events; the panel and the other widgets clear `taskbar_hover`
    -- when the pointer leaves, because the engine has no pointer-leave event.
    wm.type("taskbar", {
        attributes = {
            { name = "item_width", kind = "float", default = 168 },
            { name = "item_gap", kind = "float", default = 4 },
            { name = "background", kind = "color", default = "#202031" },
            { name = "active_background", kind = "color", default = "#313248" },
            { name = "foreground", kind = "color", default = "#cdd6f4" },
            { name = "active_color", kind = "color", default = "#89b4fa" },
            { name = "font_size", kind = "float", default = 11 },
        },
        draw = function(self, ctx)
            local a = self.attributes
            local width, height = self.rect.width, self.rect.height
            taskbar_items = {}
            if width < 24 then
                return {}
            end
            local windows = {}
            for _, window in ipairs(ctx.windows or {}) do
                windows[#windows + 1] = window
            end
            if #windows == 0 then
                return {}
            end
            -- Stable order by creation id; focusing does not reshuffle items.
            table.sort(windows, function(left, right)
                return left.id < right.id
            end)
            local gap = math.max(0, a.item_gap or 4)
            local item_width = math.min(
                a.item_width or 168,
                (width - gap * (#windows - 1)) / #windows
            )
            local size = a.font_size or 11
            local cmds = {}
            local pill_height = math.max(14, height - 8)
            local pill_y = math.max(0, (height - pill_height) / 2)
            for index, window in ipairs(windows) do
                local x = (index - 1) * (item_width + gap)
                if x + 1 > width then
                    break
                end
                local cell = math.min(item_width, width - x)
                if cell > 4 then
                    local active = window.focused == true
                    local hovered = taskbar_hover == window.id
                    local fill = active and (a.active_background or "#313248")
                        or (hovered and "#2a2a3e" or (a.background or "#202031"))
                    push_pill(cmds, x, pill_y, cell, pill_height, fill, 0)
                    if active then
                        push_quad(cmds, x + 4, pill_y, math.max(0, cell - 8), 1, "#ffffff1f", 1)
                        push_pill(
                            cmds,
                            x,
                            pill_y,
                            math.min(3, cell),
                            pill_height,
                            a.active_color or "#89b4fa",
                            1
                        )
                    elseif hovered then
                        push_quad(cmds, x + 4, pill_y, math.max(0, cell - 8), 1, "#ffffff12", 1)
                    end
                    local accent = app_accent(window.attributes, window.name)
                    if cell >= 24 then
                        local dot = math.min(6, math.max(3, cell / 12))
                        local dot_x = x + 10
                        local dot_y = pill_y + (pill_height - dot) / 2
                        push_quad(cmds, dot_x, dot_y, dot, dot, active and accent or "#8a8a9e", 2)
                    end
                    if cell >= 44 then
                        local dot = math.min(6, math.max(3, cell / 12))
                        cmds[#cmds + 1] = {
                            text = fit_text(window_label(window), cell - 30, size),
                            x = x + 10 + dot + 8,
                            y = math.max(0, pill_y + (pill_height - size) / 2),
                            size = size,
                            color = active and (a.foreground or "#cdd6f4") or "#a6adc8",
                            z = 2,
                        }
                    end
                    taskbar_items[#taskbar_items + 1] = {
                        id = window.id,
                        x = x,
                        width = cell,
                    }
                end
            end
            return cmds
        end,
        on_pointer_move = function(self, event)
            local hover = nil
            for _, item in ipairs(taskbar_items) do
                if event.local_x >= item.x and event.local_x < item.x + item.width then
                    hover = item.id
                    break
                end
            end
            taskbar_hover = hover
            return { consume = true }
        end,
        on_pointer_down = function(self, event)
            local x = event.local_x
            for _, item in ipairs(taskbar_items) do
                if x >= item.x and x < item.x + item.width then
                    taskbar_hover = item.id
                    return {
                        consume = true,
                        windows = close_launcher({ {
                            id = item.id,
                            visible = true,
                            focus = true,
                            raise = true,
                            set = { minimized = false },
                        } }),
                    }
                end
            end
            return { consume = true }
        end,
    })

    -- Launcher modal: a normal scene object toggled through the same
    -- `windows` visibility action as client windows. It is centered, draws its
    -- own card/shadow (no rounded-rect shader, so the card stays rectangular
    -- with a 1 px accent edge), and lists only allowlisted command names.
    --
    -- Open/close fade is intentionally not attempted: `on_frame` targets are
    -- one-shot per config build (the workspace only re-arms an object after a
    -- rebuild or a tree-size change), so a handler that finishes while the
    -- menu is closed never runs again, and keeping it alive would pin the
    -- compositor at 60 fps while idle. The modal therefore appears atomically;
    -- the static card is tuned to carry the transition instead.
    wm.type("launcher", {
        attributes = {
            { name = "item_height", kind = "int", default = 150 },
            { name = "padding", kind = "int", default = launcher_metrics.padding },
            { name = "font_size", kind = "float", default = 12 },
            { name = "background", kind = "color", default = "#202031" },
            { name = "foreground", kind = "color", default = "#cdd6f4" },
            { name = "hint_color", kind = "color", default = "#6c7086" },
            { name = "accent", kind = "color", default = "#89b4fa" },
            { name = "border", kind = "color", default = "#45475a" },
        },
        draw = function(self, ctx)
            local a = self.attributes
            local width, height = self.rect.width, self.rect.height
            launcher_items = {}
            if width <= 0 or height <= 0 then
                return {}
            end
            local padding = a.padding or launcher_metrics.padding
            local size = a.font_size or 12
            local count = #launcher_commands
            local gap = launcher_metrics.gap
            local title_height = launcher_metrics.title_height
            local footer_height = launcher_metrics.footer_height
            local cmds = {}

            -- Modal scrim: one translucent quad covering the output. It is
            -- drawn from the launcher object, so it does not need its own tree
            -- node and disappears with the card. Clients still receive clicks
            -- through it; the desktop/panel/window handlers dismiss instead.
            if ctx ~= nil and ctx.width ~= nil and ctx.height ~= nil then
                push_quad(
                    cmds,
                    -self.rect.x,
                    -self.rect.y,
                    ctx.width,
                    ctx.height,
                    "#07070db8",
                    -20
                )
            end

            -- Emulated blur: three hard offset quads with decreasing alpha.
            -- There is no blur shader and adding one is out of scope for the
            -- default config; the stack reads as a soft edge at this size.
            push_quad(cmds, 10, 18, width, height, "#00000038", -13)
            push_quad(cmds, 6, 12, width, height, "#00000050", -12)
            push_quad(cmds, 3, 6, width, height, "#00000068", -11)

            local background = a.background or "#202031"
            for _, strip in ipairs(gradient_rects(
                0,
                0,
                width,
                height,
                mix_color(background, "#ffffff", 0.06),
                mix_color(background, "#000000", 0.45),
                0,
                18
            )) do
                cmds[#cmds + 1] = strip
            end
            -- Hairline frame: a brighter top edge and a subtle accent segment
            -- under the title.
            push_quad(cmds, 0, 0, width, 1, "#ffffff26", 1)
            push_quad(cmds, 0, height - 1, width, 1, "#00000066", 1)
            push_quad(cmds, 0, 0, 1, height, a.border or "#45475a", 1)
            push_quad(cmds, width - 1, 0, 1, height, a.border or "#45475a", 1)
            push_quad(cmds, padding, title_height - 16, width - padding * 2, 1, "#ffffff14", 1)

            -- Header: accent bar + title + item count.
            push_quad(cmds, padding, 21, 3, 18, a.accent or "#89b4fa", 2)
            cmds[#cmds + 1] = {
                text = "Applications",
                x = padding + 14,
                y = 20,
                size = 16,
                color = a.foreground or "#cdd6f4",
                z = 2,
            }
            local count_label = string.format("%d apps", count)
            local count_size = 10
            cmds[#cmds + 1] = {
                text = count_label,
                x = width - padding - approximate_text_width(count_label, count_size),
                y = 24,
                size = count_size,
                color = a.hint_color or "#6c7086",
                z = 2,
            }

            -- Three columns of equal cards. The grid is recomputed from the
            -- live rect, so a narrow output shrinks the cards instead of
            -- letting them escape the card.
            local inner = math.max(0, width - padding * 2)
            local card_width = math.max(1, (inner - gap * (count - 1)) / count)
            local card_height = math.min(
                a.item_height or launcher_metrics.item_height,
                math.max(76, height - title_height - footer_height - padding)
            )
            local available = math.max(0, height - title_height - footer_height - padding)
            local card_y = title_height + math.max(0, (available - card_height) / 2)
            local icon_size = math.max(
                18,
                math.min(
                    launcher_metrics.icon_size,
                    card_width * 0.42,
                    card_height * 0.38
                )
            )
            for index, entry in ipairs(launcher_commands) do
                local card_x = padding + (index - 1) * (card_width + gap)
                local hovered = launcher_hover == index
                local pressed = launcher_pressed == index
                local fill = "#2b2b40"
                if pressed then
                    fill = with_alpha(a.accent or "#89b4fa", 0.30)
                elseif hovered then
                    fill = "#363653"
                end
                push_rounded(cmds, card_x, card_y, card_width, card_height, 8, fill, 1)
                push_quad(
                    cmds,
                    card_x + 4,
                    card_y,
                    math.max(0, card_width - 8),
                    1,
                    hovered and with_alpha(a.accent or "#89b4fa", 0.55) or "#ffffff12",
                    2
                )
                if hovered or pressed then
                    push_quad(
                        cmds,
                        card_x,
                        card_y + card_height - 2,
                        card_width,
                        2,
                        with_alpha(a.accent or "#89b4fa", pressed and 1.0 or 0.6),
                        2
                    )
                end
                -- Icon plate: a small rounded tile behind the PNG, so the
                -- 24 px builtin icon does not float in an empty card.
                local tile = math.min(card_width - 16, math.max(36, icon_size + 20))
                local tile_x = card_x + (card_width - tile) / 2
                local tile_y = card_y + 22
                push_rounded(
                    cmds,
                    tile_x,
                    tile_y,
                    tile,
                    tile,
                    10,
                    hovered and with_alpha(a.accent or "#89b4fa", 0.22) or "#ffffff17",
                    2
                )
                push_quad(cmds, tile_x + 8, tile_y, math.max(0, tile - 16), 1, "#ffffff1f", 3)
                if entry.icon ~= nil then
                    cmds[#cmds + 1] = {
                        image = entry.icon,
                        x = card_x + (card_width - icon_size) / 2,
                        y = tile_y + (tile - icon_size) / 2,
                        width = icon_size,
                        height = icon_size,
                        z = 3,
                    }
                end
                local label_y = card_y + card_height - 42
                local label = fit_text(entry.label, card_width - 12, size)
                cmds[#cmds + 1] = {
                    text = label,
                    x = card_x + (card_width - approximate_text_width(label, size)) / 2,
                    y = label_y,
                    size = size,
                    color = a.foreground or "#cdd6f4",
                    z = 3,
                }
                local hint = fit_text(entry.argv[1] or "", card_width - 12, size - 2)
                cmds[#cmds + 1] = {
                    text = hint,
                    x = card_x
                        + (card_width - approximate_text_width(hint, size - 2)) / 2,
                    y = label_y + size + 4,
                    size = size - 2,
                    color = a.hint_color or "#6c7086",
                    z = 3,
                }
                launcher_items[#launcher_items + 1] = {
                    x = card_x,
                    y = card_y,
                    width = card_width,
                    height = card_height,
                    command = entry.command,
                }
            end

            -- Footer hint. It doubles as documentation for the Esc shortcut,
            -- which lives in `wm.global` rather than this handler.
            cmds[#cmds + 1] = {
                text = "Click an app  ·  Esc closes",
                x = padding,
                y = height - footer_height + 6,
                size = 9,
                color = a.hint_color or "#6c7086",
                z = 2,
            }
            return cmds
        end,
        on_pointer_move = function(self, event)
            local found = nil
            for index, item in ipairs(launcher_items) do
                if event.local_x >= item.x and event.local_x < item.x + item.width
                    and event.local_y >= item.y and event.local_y < item.y + item.height then
                    found = index
                    break
                end
            end
            launcher_hover = found
            taskbar_hover = nil
            return { consume = true }
        end,
        on_pointer_down = function(self, event)
            launcher_pressed = nil
            for index, item in ipairs(launcher_items) do
                if event.local_x >= item.x and event.local_x < item.x + item.width
                    and event.local_y >= item.y and event.local_y < item.y + item.height then
                    launcher_pressed = index
                    break
                end
            end
            return { consume = true }
        end,
        on_pointer_up = function(self, event)
            launcher_pressed = nil
            return { consume = true }
        end,
        -- Launch on click, not on press: the card gets a visible pressed state
        -- and a drag off the item cancels the launch (the engine only sends
        -- `click` when the release happens over the same object).
        on_click = function(self, event)
            local launched = false
            for _, item in ipairs(launcher_items) do
                if event.local_x >= item.x and event.local_x < item.x + item.width
                    and event.local_y >= item.y and event.local_y < item.y + item.height then
                    local ok, error = pcall(wm.exec, item.command)
                    if not ok then
                        -- Missing binaries are logged; the compositor stays up.
                        wm.log("launcher: " .. tostring(error))
                    end
                    launched = true
                    break
                end
            end
            launcher_pressed = nil
            if not launched then
                -- Clicks on the title/padding keep the modal open.
                return { consume = true }
            end
            launcher_hover = nil
            launcher_open = false
            return { consume = true, windows = { { id = self.id, visible = false } } }
        end,
    })

    wm.behavior("window", {
        draw = function(self)
            local a = self.attributes
            local w, h = self.rect.width, self.rect.height
            local th = math.max(0, math.min(a.title_height or 24, h))
            local focused = self.focused == true
            local cmds = {}
            -- Emulated blur: a focused window gets a three-step shadow, an
            -- unfocused one only a single muted quad. No blur shader.
            if w > 0 and h > 0 then
                if focused then
                    push_quad(cmds, 7, 12, w, h, "#00000026", -4)
                    push_quad(cmds, 4, 8, w, h, "#0000003d", -3)
                    push_quad(cmds, 2, 5, w, h, "#0000005c", -2)
                else
                    push_quad(cmds, 3, 5, w, h, "#00000040", -2)
                end
            end
            -- Opaque underlay so a window without a client buffer does not
            -- show the wallpaper through its content area.
            push_quad(cmds, 0, 0, w, h, "#14141e", 0)
            local bg = a.background
            if bg and bg ~= "#00000000" then
                push_quad(cmds, 0, 0, w, h, bg, 0)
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
                local base_title = a.title_background or "#20202e"
                local top, bottom
                if focused then
                    top = mix_color(base_title, "#ffffff", 0.10)
                    bottom = mix_color(base_title, "#000000", 0.25)
                else
                    top = mix_color(base_title, "#000000", 0.08)
                    bottom = mix_color(base_title, "#000000", 0.40)
                end
                for _, strip in ipairs(gradient_rects(0, 0, w, th, top, bottom, 2, 4)) do
                    cmds[#cmds + 1] = strip
                end
                push_quad(cmds, 0, 0, w, 1, "#ffffff14", 3)
                push_quad(cmds, 0, math.max(0, th - 1), w, 1, "#00000070", 3)

                local accent = app_accent(a, "window")
                if not focused then
                    accent = "#5a5a72"
                end
                push_quad(
                    cmds,
                    10,
                    math.max(0, (th - 14) / 2),
                    3,
                    math.min(14, math.max(0, th - 8)),
                    accent,
                    4
                )

                local label = a.app_id
                if label == nil or label == "" then
                    label = a.title
                end
                if label == nil or label == "" then
                    label = "Window"
                end
                local buttons = window_buttons(self)
                local label_right = w - 10
                if buttons[1] ~= nil then
                    label_right = buttons[1].x - 8
                end
                local size = math.min(13, math.max(1, th - 10))
                local title_color = a.title_color or "#cdd6f4"
                if not focused then
                    title_color = mix_color(title_color, "#20202e", 0.45)
                end
                cmds[#cmds + 1] = {
                    text = fit_text(label, math.max(0, label_right - 22), size),
                    x = 20,
                    y = math.max(0, (th - size) / 2),
                    size = size,
                    color = title_color,
                    z = 4,
                }

                local glyphs = {
                    minimize = "-",
                    maximize = "+",
                    close = "x",
                }
                local glyph_colors = {
                    minimize = focused and "#f9e2af" or "#6c7086",
                    maximize = focused and "#a6e3a1" or "#6c7086",
                    close = focused and "#f38ba8" or "#8a6d7c",
                }
                for _, button in ipairs(buttons) do
                    -- Ghost buttons: the close control gets a translucent red
                    -- plate so it is discoverable, the other two stay flat.
                    -- Hover/press colouring is not available: the engine has
                    -- no pointer-leave event and the press closes immediately.
                    if button.kind == "close" and focused then
                        push_pill(
                            cmds,
                            button.x,
                            button.y,
                            button.width,
                            button.height,
                            "#f38ba840",
                            5
                        )
                    elseif focused then
                        push_pill(
                            cmds,
                            button.x,
                            button.y,
                            button.width,
                            button.height,
                            "#ffffff0a",
                            5
                        )
                    end
                    local glyph = glyphs[button.kind]
                    local glyph_size = math.max(1, button.height - 6)
                    cmds[#cmds + 1] = {
                        text = glyph,
                        x = button.x
                            + (button.width - approximate_text_width(glyph, glyph_size)) / 2,
                        y = button.y + (button.height - glyph_size) / 2,
                        size = glyph_size,
                        color = glyph_colors[button.kind],
                        z = 6,
                    }
                end
            end
            local color = a.border_color or "#45475a"
            local bw = a.border_width or 0
            if focused then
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
                rect = place_window(event, self),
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
            -- Re-open a floating dialog that ended up completely off-screen
            -- (resolution change or a stale user.json rect), without moving
            -- ordinary windows the user positioned. Wayland reports app_id
            -- after `window_open`, so a dialog still at the generic cascade
            -- size is recentered when its name becomes known.
            if window_floats(self) then
                if not window_on_screen(self.rect, event)
                    or (self.rect.width >= 700 and self.rect.height >= 500) then
                    actions[1].rect = place_window(event, self)
                end
            end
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
            taskbar_hover = nil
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
                        return dismiss_launcher(minimize_window(event, self))
                    elseif button.kind == "maximize" then
                        return dismiss_launcher(toggle_maximize(event, self))
                    end
                    return dismiss_launcher({
                        consume = true,
                        windows = { { id = self.id, close = true } },
                    })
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
                return dismiss_launcher({
                    consume = true,
                    capture = true,
                    focus = true,
                    raise = true,
                })
            end
            if title > 0 and y < title then
                window_drag = {
                    id = self.id,
                    mode = "move",
                    start_x = event.x,
                    start_y = event.y,
                    rect = r,
                }
                return dismiss_launcher({
                    consume = true,
                    capture = true,
                    focus = true,
                    raise = true,
                })
            end
            -- Client content: focus/raise, but let the press reach the surface.
            return dismiss_launcher({ focus = true, raise = true })
        end,
        on_pointer_move = function(self, event)
            local d = window_drag
            if d == nil or d.id ~= self.id then
                -- Moving from a taskbar pill into a client window must not leave
                -- the pill highlighted: this handler is the only event that
                -- arrives when the pointer crosses onto a surface.
                taskbar_hover = nil
                launcher_hover = nil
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
            local cmds = {}
            if w > 0 and h > 0 then
                push_quad(cmds, 3, 6, w, h, "#00000040", -2)
            end
            cmds[#cmds + 1] = {
                texture = true,
                x = 0,
                y = 0,
                width = w,
                height = h,
                tint = "#ffffff",
                z = 0,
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
            local key = event.key
            -- Escape dismisses the launcher even with no modifier. It is
            -- consumed only while the dropdown is open.
            if key == 1 and launcher_open then
                return { consume = true, windows = close_launcher({}) }
            end
            if not event.alt then
                return false
            end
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
        -- Vertical ramp from the generic object renderer; the flat
        -- `background` above remains the fallback if the gradient is edited
        -- into an invalid shape.
        background_gradient = { "#272740", "#171724" },
        -- A 1 px border is the closest the generic renderer gets to the
        -- hairline highlight/shadow pair: it is drawn on every edge at once.
        border_color = "#30304a",
        border_width = 1,
        shadow = "#00000080",
        shadow_offset = { 0, 3 },
        foreground = config.panel.foreground,
        thickness = config.panel.height,
    })
    -- Logical-pixel resize band around left/right/bottom window edges.
    -- Increase if corners are hard to hit on a high-DPI display.
    wm.style("theme", "window", {
        resize_grip = 16,
        -- 30 px titlebar: the button hit boxes stay 18 px with a 6 px gap so
        -- the existing Lua chrome geometry keeps working.
        title_height = 30,
        title_color = "#e6e9ff",
        title_background = "#24243a",
        border_color = "#34344a",
        border_width = 1,
        focus_border = config.focus.border,
        focus_width = config.focus.width,
    })
    wm.style("theme", "text", {
        color = config.panel.foreground,
        size = 16,
    })
    wm.style("theme", ".panel-title", {
        color = config.panel.foreground,
        size = 13,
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

    -- Full-output scene object below client windows. Two jobs: it draws the
    -- vignette over the builtin wallpaper, and it gives empty desktop clicks a
    -- target so "click outside" can dismiss the launcher. It is not a
    -- privileged layer: the same object API and hit-testing apply.
    wm.type("desktop", { attributes = {} })
    wm.spawn("desktop", nil, {
        name = "desktop",
        z = -2500,
        rect = {
            x = 0,
            y = 0,
            width = config.desktop.width,
            height = config.desktop.height,
        },
        draw = function(self, ctx)
            local w = math.max(0, ctx.width or self.rect.width)
            local h = math.max(0, ctx.height or self.rect.height)
            local cmds = {}
            -- Stepped vignette: separate bands (no overlap) with a quadratic
            -- falloff, so the edge reads as a smooth darkening instead of the
            -- hard seam two large translucent rectangles would leave. No
            -- shader, no external image.
            local function bands(horizontal, side, depth, steps, alpha)
                depth = math.min(depth, horizontal and w / 2 or h / 2)
                steps = math.max(1, steps)
                local step = depth / steps
                for index = 0, steps - 1 do
                    local t = (index + 0.5) / steps
                    local color = with_alpha("#05050b", alpha * (1 - t) * (1 - t))
                    local offset = index * step
                    if horizontal then
                        local x = side == "left" and offset or (w - depth + (steps - 1 - index) * step)
                        push_quad(cmds, x, 0, step, h, color, 0)
                    else
                        local y = side == "top" and offset or (h - depth + (steps - 1 - index) * step)
                        push_quad(cmds, 0, y, w, step, color, 0)
                    end
                end
            end
            bands(true, "left", 180, 18, 0.16)
            bands(true, "right", 180, 18, 0.16)
            bands(false, "top", 110, 10, 0.10)
            bands(false, "bottom", 190, 16, 0.20)
            return cmds
        end,
        on_pointer_down = function(self, event)
            if launcher_open then
                return close_launcher({ consume = true })
            end
            return { consume = true }
        end,
        on_pointer_move = function(self, event)
            taskbar_hover = nil
            launcher_hover = nil
            return { consume = true }
        end,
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
        -- Clicking empty panel space dismisses the launcher. Child widgets are
        -- hit first, so this never steals their clicks.
        on_pointer_down = function(self, event)
            if launcher_open then
                return { consume = true, windows = close_launcher({}) }
            end
            return false
        end,
        -- Moves that reach the panel (over its title, clock or empty space)
        -- clear the taskbar highlight; there is no pointer-leave event.
        on_pointer_move = function(self, event)
            taskbar_hover = nil
            launcher_hover = nil
            return false
        end,
    })

    local slots = panel_slots(config.desktop.width)

    wm.spawn("text", panel, {
        name = "panel-title",
        classes = { "panel-title" },
        z = 1001,
        rect = slots.title,
        attributes = {
            content = config.name,
            size = 13,
            color = config.panel.foreground,
        },
    })

    wm.spawn("workspace-bar", panel, {
        name = "workspaces",
        z = 1001,
        rect = slots.workspaces,
        attributes = {
            count = workspace_limit,
            active_color = config.focus.border,
            inactive_color = "#262636",
            foreground = "#11111b",
            font_size = 11,
        },
    })

    wm.spawn("button", panel, {
        name = "menu",
        z = 1001,
        rect = slots.menu,
        attributes = {
            label = "Menu",
            background = "#252536",
            foreground = "#a6adc8",
        },
        -- Custom draw so the builtin terminal icon and the label share the
        -- badge rectangle instead of the generic icon/text stack overlapping.
        -- The node keeps the builtin `button` type and its style attributes.
        draw = function(self)
            local a = self.attributes
            local w, h = self.rect.width, self.rect.height
            local cmds = {}
            local active = launcher_open
            push_pill(cmds, 0, 0, w, h, a.background or "#252536", 0)
            if active then
                push_pill(cmds, 0, 0, w, h, with_alpha("#89b4fa", 0.16), 1)
            end
            push_quad(
                cmds,
                3,
                0,
                math.max(0, w - 6),
                1,
                active and with_alpha("#89b4fa", 0.55) or "#ffffff14",
                1
            )
            cmds[#cmds + 1] = {
                image = "icon-terminal",
                x = 10,
                y = math.max(0, (h - 16) / 2),
                width = 16,
                height = 16,
                z = 2,
            }
            cmds[#cmds + 1] = {
                text = "Menu",
                x = 32,
                y = math.max(0, (h - 13) / 2),
                size = 13,
                color = active and "#e6e9ff" or (a.foreground or "#a6adc8"),
                z = 2,
            }
            return cmds
        end,
        -- The launcher is a normal scene object; only its visibility changes.
        on_click = function(self, event)
            launcher_open = not launcher_open
            if launcher_id == nil then
                return { consume = true }
            end
            return {
                consume = true,
                windows = { { id = launcher_id, visible = launcher_open } },
            }
        end,
    })

    wm.spawn("taskbar", panel, {
        name = "taskbar",
        z = 1001,
        rect = slots.taskbar,
        attributes = {
            item_width = 168,
            item_gap = 4,
            active_color = config.focus.border,
            font_size = 11,
        },
    })

    wm.spawn("clock", panel, {
        name = "clock",
        z = 1001,
        rect = slots.clock,
        attributes = {
            foreground = config.panel.foreground,
            date_color = "#7f849c",
            font_size = 13,
            hour12 = false,
        },
    })

    launcher_id = wm.spawn("launcher", nil, {
        name = "launcher",
        z = 1500,
        visible = false,
        rect = launcher_rect(config.desktop.width, config.desktop.height),
        attributes = {
            item_height = 150,
            padding = launcher_metrics.padding,
            background = "#202031",
            foreground = "#cdd6f4",
            accent = config.focus.border,
        },
    })

    wm.spawn("badge", nil, {
        name = "version-chip",
        classes = { "badge" },
        rect = {
            x = 16,
            y = config.desktop.height - 42,
            width = 120,
            height = 26,
        },
        attributes = {
            label = "OuroborosWM",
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

layout_rules.desktop = function(object, ctx)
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
    return place(object, panel_slots(ctx.width).title)
end

layout_rules.button = function(object, ctx)
    return place(object, panel_slots(ctx.width).menu)
end

layout_rules.badge = function(object, ctx)
    return rect(object, 16, ctx.height - 42, 96, 26)
end

layout_rules["workspace-bar"] = function(object, ctx)
    return place(object, panel_slots(ctx.width).workspaces)
end

layout_rules.taskbar = function(object, ctx)
    return place(object, panel_slots(ctx.width).taskbar)
end

layout_rules.clock = function(object, ctx)
    return place(object, panel_slots(ctx.width).clock)
end

layout_rules.launcher = function(object, ctx)
    local slot = launcher_rect(ctx.width, ctx.height)
    return rect(object, slot.x, slot.y, slot.width, slot.height)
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
