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
    launcher = {
        -- Prefix for entries with `Terminal=true`; the compositor never
        -- guesses a terminal for you.
        terminal = { "kitty", "-e" },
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
    session_width = 36,
    title_width = 170,
    taskbar_min_width = 120,
    gap = 10,
    session_gap = 6,
}

local function panel_slots(width)
    local m = panel_metrics
    local height = config.panel.height
    local inner = math.max(0, height - 8)
    local menu = { x = m.padding, y = 4, width = m.menu_width, height = inner }

    local workspace_x = menu.x + menu.width + m.gap
    local session_space = m.session_width + m.padding
    local clock_space = m.clock_width + m.session_gap + session_space
    local workspace_width = math.min(
        m.workspace_slot * m.workspace_count,
        math.max(0, width - workspace_x - clock_space)
    )
    local workspaces = {
        x = workspace_x,
        y = 4,
        width = workspace_width,
        height = inner,
    }

    -- The power button owns the far right corner; the clock sits immediately
    -- to its left. On very narrow outputs both slots shrink instead of
    -- colliding with the workspace bar or escaping the panel.
    local right = width - m.padding
    local session_x = math.max(workspace_x + workspace_width + m.gap, right - m.session_width)
    local session_width = math.max(0, math.min(m.session_width, right - session_x))
    local session = { x = session_x, y = 4, width = session_width, height = inner }

    local clock_x = session_x - m.session_gap - m.clock_width
    local clock_width = m.clock_width
    if clock_x < workspace_x + workspace_width + m.gap then
        clock_x = workspace_x + workspace_width + m.gap
        clock_width = math.max(0, math.min(m.clock_width, session_x - m.session_gap - clock_x))
    end
    local clock = { x = clock_x, y = 4, width = clock_width, height = inner }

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
        session = session,
    }
end

-- Launcher metrics, shared by draw, hit-testing and keyboard scrolling. The
-- list is a Rofi-style vertical stack; entries come from `wm.apps()` (XDG
-- `.desktop` files), not from a hardcoded allowlist.
local launcher_metrics = {
    padding = 14,
    width = 520,
    height = 420,
    gap = 2,
    title_height = 56,
    footer_height = 26,
    item_height = 40,
    icon_size = 24,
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

-- Session menu: fixed allowlist of actions handed to `wm.session`. Labels are
-- user-facing; `action` is the only value Lua may pass to the Rust allowlist.
local session_actions = {
    { label = "Log out", action = "logout" },
    { label = "Reboot", action = "reboot" },
    { label = "Shut down", action = "poweroff" },
    { label = "Suspend", action = "suspend" },
}

local session_metrics = {
    width = 190,
    padding = 8,
    header_height = 30,
    item_height = 30,
    item_gap = 2,
    footer_height = 22,
    gap = 4,
}

local function session_menu_rect(width, height)
    width = width or config.desktop.width
    height = height or config.desktop.height
    local card_width = math.min(session_metrics.width, math.max(0, width - 16))
    local rows = #session_actions * session_metrics.item_height
    local card_height = session_metrics.header_height
        + rows
        + session_metrics.footer_height
        + session_metrics.padding
    local x = math.max(8, width - card_width - 8)
    local y = math.min(
        math.max(0, config.panel.height + session_metrics.gap),
        math.max(0, height - card_height - 8)
    )
    return { x = x, y = y, width = card_width, height = card_height }
end

-- The row rectangles are the single source for drawing and hit-testing, so a
-- click always lands on the label the user sees.
local function session_rows(menu)
    local rows = {}
    local width = math.max(0, menu.rect.width - session_metrics.padding)
    for index, entry in ipairs(session_actions) do
        rows[index] = {
            x = session_metrics.padding / 2,
            y = session_metrics.header_height
                + (index - 1) * session_metrics.item_height
                + session_metrics.item_gap / 2,
            width = width - session_metrics.padding / 2,
            height = session_metrics.item_height - session_metrics.item_gap,
            entry = entry,
        }
    end
    return rows
end

-- Declarative UI. The Rust core only creates the root; every visible shell
-- object below is an ordinary tree node on the same API as client windows.
-- `ui()` is called by the UI loader and never by the layout engine.
function ui()
    -- Wall-clock label for the panel clock. It lives in a Lua upvalue instead
    -- of an attribute so the one-second timer never writes user.json.
    local clock_label = "--:--"
    local clock_date = ""
    -- Item geometry from the last taskbar/launcher draw, reused by hit tests.
    local taskbar_items = {}
    local launcher_items = {}
    local launcher_apps = {}
    local launcher_scroll = 0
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
    local launcher_scrim_id = nil
    -- Keyboard navigation state. Cards are filtered by a plain substring of
    -- label/command, and `launcher_index` points into the filtered list.
    local launcher_index = 1
    local launcher_query = ""
    -- Titlebar control feedback. The geometry still comes from
    -- `window_buttons`; these only remember which control is hovered/pressed.
    local window_button_hover = nil
    local window_button_pressed = nil

    -- Session menu: visibility and hover are Lua policy, like the launcher.
    -- `session_menu_id` is assigned after the scene is spawned; handlers guard
    -- on nil so a click before that cannot fail.
    local session_open = false
    local session_menu_id = nil
    local session_hover = nil
    local session_pressed = nil
    local wm_version = tostring(wm.version or "")

    -- Transient animation state. Keys are `"window:<id>"`, `"launcher"` and
    -- `"session"`; values never persist to user.json. Geometry stays final in
    -- the tree, while draw applies a short fade/slide so clients are not
    -- resized on every frame.
    local animations = {}
    local window_close_allowed = {}
    local launcher_closing = false
    local session_closing = false

    -- Built-in PNG icons and the wallpaper are embedded in the binary as
    -- `builtin:<name>` images, so the shipped config stays self-contained.
    wm.image("wallpaper", "builtin:wallpaper")
    -- Animated SPIR-V wallpaper: one Voronoi layer warped by slow swells.
    -- `builtin:` reads the shader embedded in the binary, so the default
    -- config needs no files next to init.lua. Parameters are exposed to the
    -- style cascade below through the `shader` map; order matters.
    wm.material("sea", {
        vertex = "builtin:sea.vert",
        fragment = "builtin:sea.frag",
        parameters = { "speed", "scale", "warp", "foam", "glint", "vignette", "contrast" },
    })
    -- Moving-window wake. The desktop draw below feeds previous/current window
    -- centres from `ctx.windows`; no Rust-side window special case is involved.
    wm.material("wake", {
        vertex = "builtin:wake.vert",
        fragment = "builtin:wake.frag",
        parameters = {
            "prev_x",
            "prev_y",
            "cur_x",
            "cur_y",
            "energy",
            "frequency",
            "thickness",
            "reserved",
        },
    })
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

    -- Animations are Lua-only policy: the tree keeps the final rectangle, so
    -- xdg configure is sent once, and `on_frame` emits a presentation transform.
    local function start_animation(
        key,
        duration,
        from_alpha,
        to_alpha,
        from_dy,
        to_dy,
        kind,
        from_rect,
        to_rect
    )
        animations[key] = {
            elapsed = 0,
            duration = math.max(1, duration),
            from_alpha = from_alpha,
            to_alpha = to_alpha,
            from_dy = from_dy,
            to_dy = to_dy,
            alpha = from_alpha,
            dy = from_dy,
            kind = kind,
            from_rect = from_rect,
            to_rect = to_rect,
        }
        return animations[key]
    end

    local function window_key(id)
        return "window:" .. tostring(id)
    end

    local function start_window_animation(
        id,
        kind,
        duration,
        from_alpha,
        to_alpha,
        from_dy,
        to_dy,
        from_rect,
        to_rect
    )
        return start_animation(
            window_key(id),
            duration,
            from_alpha,
            to_alpha,
            from_dy,
            to_dy,
            kind,
            from_rect,
            to_rect
        )
    end

    -- Advances an animation and returns `(anim, done)`. Callers stop their
    -- `on_frame` handler when `done` is true; the engine re-arms it from the
    -- next event that starts a transition.
    local function step_animation(key, dt_ms)
        local anim = animations[key]
        if anim == nil then
            return nil, true
        end
        anim.elapsed = anim.elapsed + math.max(0, tonumber(dt_ms) or 0)
        local t = math.min(1, anim.elapsed / anim.duration)
        local eased = 1 - (1 - t) * (1 - t) * (1 - t)
        anim.alpha = anim.from_alpha + (anim.to_alpha - anim.from_alpha) * eased
        anim.dy = anim.from_dy + (anim.to_dy - anim.from_dy) * eased
        if anim.from_rect and anim.to_rect then
            anim.rect = {
                x = anim.from_rect.x + (anim.to_rect.x - anim.from_rect.x) * eased,
                y = anim.from_rect.y + (anim.to_rect.y - anim.from_rect.y) * eased,
                width = anim.from_rect.width
                    + (anim.to_rect.width - anim.from_rect.width) * eased,
                height = anim.from_rect.height
                    + (anim.to_rect.height - anim.from_rect.height) * eased,
            }
        end
        if t >= 1 then
            return anim, true
        end
        return anim, false
    end

    local function gradient_rects(x, y, width, height, top, bottom, z, steps)
        steps = math.max(1, steps or 10)
        local cmds = {}
        if width <= 0 or height <= 0 then
            return cmds
        end
        local band = height / steps
        for index = 0, steps - 1 do
            local band_y = y + band * index
            -- Interior strips overlap by half a pixel to hide seams; the last
            -- strip is clamped so the ramp never bleeds past `height` (that
            -- used to leave a hairline across the window titlebar).
            local band_height = index == steps - 1
                and math.max(0, y + height - band_y)
                or band + 0.5
            cmds[#cmds + 1] = {
                x = x,
                y = band_y,
                width = width,
                height = band_height,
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
    -- Touchpad gestures are policy too. A claimed 3/4-finger swipe
    -- accumulates libinput units between begin and end; the release decides
    -- whether it was a workspace switch (horizontal) or maximize/minimize
    -- (vertical). The thresholds scale with output height.
    local gesture_dx = 0
    local gesture_dy = 0
    local gesture_fingers = 0
    local gesture_claimed = false
    -- Super is a modifier: opening the launcher waits for a clean release so a
    -- Super+key chord is never swallowed by the launcher toggle.
    local super_down = false
    local super_used = false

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

    local function window_fullscreen(window)
        return window_attribute(window, "fullscreen", false) == true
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
    -- Titlebar geometry is shared by draw and hit-testing, so the visible
    -- control rect is exactly the clickable one. A 30 px bar leaves 5 px of
    -- breathing room above/below 20 px controls on one baseline.
    local TITLEBAR_HEIGHT = 30
    local TITLEBAR_TEXT_SIZE = 13

    local function window_buttons(self)
        local a = self.attributes
        local w, h = self.rect.width, self.rect.height
        local th = math.max(0, math.min(a.title_height or TITLEBAR_HEIGHT, h))
        local size = math.min(20, math.max(12, math.floor(th - 10)))
        -- Below this width the title label has no room left; hiding the
        -- controls is cleaner than overlapping the title.
        if th < 16 or w < size * 3 + 44 then
            return {}
        end
        local gap = 4
        local y = math.floor((th - size) / 2)
        local x = math.max(6, w - 8 - size * 3 - gap * 2)
        return {
            { kind = "minimize", x = x, y = y, width = size, height = size },
            { kind = "maximize", x = x + size + gap, y = y, width = size, height = size },
            { kind = "close", x = x + (size + gap) * 2, y = y, width = size, height = size },
        }
    end

    local function window_button_at(self, x, y)
        for _, button in ipairs(window_buttons(self)) do
            if x >= button.x and x < button.x + button.width
                and y >= button.y and y < button.y + button.height then
                return button
            end
        end
        return nil
    end

    -- Controls are drawn as primitives instead of font glyphs: a hyphen, a
    -- square outline and a two-stroke cross keep the same optical weight and
    -- baseline regardless of the font's hyphen/x metrics.
    local function push_window_icon(cmds, button, color, z)
        local cx = button.x + button.width / 2
        local cy = button.y + button.height / 2
        local icon = math.min(9, math.floor(button.width / 2))
        if button.kind == "minimize" then
            push_quad(cmds, cx - icon / 2, cy - 1, icon, 2, color, z)
            return
        end
        if button.kind == "maximize" then
            local left = math.floor(cx - icon / 2)
            local top = math.floor(cy - icon / 2)
            push_quad(cmds, left, top, icon, 1, color, z)
            push_quad(cmds, left, top + icon - 1, icon, 1, color, z)
            push_quad(cmds, left, top, 1, icon, color, z)
            push_quad(cmds, left + icon - 1, top, 1, icon, color, z)
            return
        end
        -- Two 1.5 px staircases read as an X at titlebar scale; the renderer
        -- has no rotated-quad primitive.
        local left = math.floor(cx - icon / 2)
        local top = math.floor(cy - icon / 2)
        for index = 0, icon - 1 do
            push_quad(cmds, left + index, top + index, 1.5, 1.5, color, z)
            push_quad(cmds, left + index, top + icon - 1 - index, 1.5, 1.5, color, z)
        end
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

    -- Dismissal is an ordinary visibility action; both menus are scene
    -- objects, not Rust popups, so Lua owns when they are shown.
    local function fuzzy_score(haystack, needle)
        if needle == "" then
            return 0
        end
        haystack = string.lower(tostring(haystack or ""))
        local position = 1
        local score = 0
        local last = 0
        for index = 1, #needle do
            local character = needle:sub(index, index)
            local found = string.find(haystack, character, position, true)
            if found == nil then
                return -1
            end
            local boundary = found == 1
                or string.find(haystack:sub(found - 1, found - 1), "[%s%-_/%.]") ~= nil
            score = score + (boundary and 9 or 2)
            if last > 0 and found == last + 1 then
                score = score + 4
            end
            last = found
            position = found + 1
        end
        return score + math.max(0, 20 - math.floor(#haystack / 4))
    end

    -- Keywords and executable names are matched as plain substrings. Fuzzy
    -- subsequences over them are far too permissive: "fire" is a subsequence
    -- of "firmware" and turns unrelated apps into results.
    local function substring_score(haystack, needle)
        if needle == "" then
            return 0
        end
        local position = string.find(
            string.lower(tostring(haystack or "")),
            needle,
            1,
            true
        )
        if position == nil then
            return -1
        end
        return 60 + math.max(0, 20 - position) + (position == 1 and 20 or 0)
    end

    local function launcher_load_apps()
        local ok, list = pcall(wm.apps)
        if ok and type(list) == "table" then
            launcher_apps = list
        else
            launcher_apps = {}
            if not ok then
                wm.log("launcher: " .. tostring(list))
            end
        end
    end

    -- Preload once during `ui()` so the engine registers theme icons before
    -- the first frame; opening the launcher only re-reads the cached list.
    launcher_load_apps()

    local function launcher_filtered(query)
        query = string.lower(tostring(query or ""))
        local list = {}
        for _, entry in ipairs(launcher_apps) do
            local name = fuzzy_score(entry.name or "", query)
            local keywords = substring_score(
                table.concat(entry.keywords or {}, " "),
                query
            )
            -- Only search name, keywords and the executable basename. Long
            -- comments match almost any fuzzy subsequence and turn the list
            -- into noise ("fire" matching btop's description, for example).
            local executable = tostring((entry.command or {})[1] or "")
            executable = executable:match("([^/]+)$") or executable
            local command = substring_score(executable, query)
            local best = math.max(name * 5, keywords * 3, command * 2)
            if query == "" or best >= 0 then
                local age_hours = math.min((entry.last_launch_age or 0) / 3600, 720)
                local frecency = (entry.launch_count or 0) * 4
                    + (720 - age_hours) / 180
                list[#list + 1] = {
                    entry = entry,
                    score = math.max(best, 0) + frecency,
                }
            end
        end
        table.sort(list, function(left, right)
            if left.score ~= right.score then
                return left.score > right.score
            end
            local left_name = string.lower(left.entry.name or "")
            local right_name = string.lower(right.entry.name or "")
            if left_name ~= right_name then
                return left_name < right_name
            end
            return tostring(left.entry.id) < tostring(right.entry.id)
        end)
        return list
    end

    local function clamp_launcher_index()
        local count = #launcher_filtered(launcher_query)
        if count == 0 then
            launcher_index = 0
        elseif launcher_index < 1 then
            launcher_index = 1
        elseif launcher_index > count then
            launcher_index = count
        end
        return count
    end

    local function launch_launcher_entry(entry)
        if entry == nil or entry.id == nil then
            return false
        end
        local prefix = config.launcher and config.launcher.terminal or nil
        local ok, error = pcall(wm.launch_app, entry.id, prefix)
        if not ok then
            -- Missing binaries are logged; the compositor stays up.
            wm.log("launcher: " .. tostring(error))
        else
            entry.launch_count = (entry.launch_count or 0) + 1
            entry.last_launch_age = 0
        end
        return true
    end

    local function launcher_rows()
        local height = launcher_rect(config.desktop.width, config.desktop.height).height
        local visible = math.max(
            1,
            math.floor(
                (height - launcher_metrics.title_height - launcher_metrics.footer_height)
                    / launcher_metrics.item_height
            )
        )
        visible = math.min(visible, 9)
        return visible
    end

    -- Rofi-style icon fallback: the desktop file's icon name is not a
    -- registered `wm.image`, so map common families to the embedded builtins
    -- and draw a letter tile for everything else.
    local function launcher_icon_name(app)
        if app.icon_image ~= nil then
            return app.icon_image
        end
        local haystack = string.lower(
            tostring(app.icon or "")
                .. " "
                .. tostring(app.name or "")
                .. " "
                .. tostring(app.id or "")
        )
        local function has(needle)
            return haystack:find(needle, 1, true) ~= nil
        end
        if has("terminal") or has("console") or has("kitty") or has("foot")
            or has("alacritty") or has("xterm") then
            return "icon-terminal"
        end
        if has("folder") or has("file") or has("thunar") or has("nautilus")
            or has("dolphin") or has("files") then
            return "icon-files"
        end
        if has("browser") or has("firefox") or has("chrom") or has("web") then
            return "icon-browser"
        end
        return nil
    end

    local function clamp_launcher_scroll()
        local count = #launcher_filtered(launcher_query)
        local visible = launcher_rows()
        if count <= visible then
            launcher_scroll = 0
        else
            launcher_scroll = math.max(0, math.min(launcher_scroll, count - visible))
        end
    end

    local function launcher_follow_selection()
        local visible = launcher_rows()
        if launcher_index <= launcher_scroll then
            launcher_scroll = launcher_index - 1
        elseif launcher_index > launcher_scroll + visible then
            launcher_scroll = launcher_index - visible
        end
        clamp_launcher_scroll()
    end

    local function set_launcher(windows, open)
        windows = windows or {}
        launcher_hover = nil
        launcher_pressed = nil
        launcher_query = ""
        launcher_index = 1
        launcher_scroll = 0
        if open then
            launcher_closing = false
            launcher_load_apps()
            if not launcher_open then
                launcher_open = true
                start_animation("launcher", 150, 0.0, 1.0, -8, 0)
            end
            if launcher_id ~= nil then
                windows[#windows + 1] = {
                    id = launcher_id,
                    visible = true,
                    animate = true,
                }
            end
            if launcher_scrim_id ~= nil then
                windows[#windows + 1] = {
                    id = launcher_scrim_id,
                    visible = true,
                    animate = true,
                }
            end
        elseif launcher_open then
            -- Keep the modal (and its scrim) visible until the fade-out ends;
            -- `on_frame` applies the hide action. Input is already released
            -- because `launcher_open` is false immediately.
            launcher_open = false
            launcher_closing = true
            start_animation("launcher", 130, 1.0, 0.0, 0, 8)
            if launcher_id ~= nil then
                windows[#windows + 1] = { id = launcher_id, animate = true }
            end
            if launcher_scrim_id ~= nil then
                windows[#windows + 1] = { id = launcher_scrim_id, animate = true }
            end
        end
        return windows
    end

    local function close_launcher(windows)
        windows = windows or {}
        if launcher_open or launcher_closing then
            return set_launcher(windows, false)
        end
        launcher_hover = nil
        launcher_pressed = nil
        return windows
    end

    local function close_session_menu(windows)
        windows = windows or {}
        session_hover = nil
        session_pressed = nil
        if session_open and session_menu_id ~= nil then
            session_open = false
            session_closing = true
            start_animation("session", 130, 1.0, 0.0, 0, 8)
            windows[#windows + 1] = { id = session_menu_id, animate = true }
        end
        return windows
    end

    -- More than one overlay can be open; every outside click/Esc path closes
    -- all of them so nothing is left floating over the desktop.
    local function close_overlays(windows)
        return close_session_menu(close_launcher(windows))
    end

    -- Handler results use the typed effect grammar. Window actions stay plain
    -- tables because the same helpers build them for workspace/minimize/
    -- maximize; this adapter turns them into `wm.effect.window` entries.
    local function window_effects(actions)
        local effects = {}
        for _, action in ipairs(actions or {}) do
            effects[#effects + 1] = wm.effect.window(action.id, {
                visible = action.visible,
                rect = action.rect,
                set = action.set,
                focus = action.focus,
                raise = action.raise,
                close = action.close,
                animate = action.animate,
            })
        end
        return effects
    end

    local function dismiss_launcher(result)
        if result == nil then
            return nil
        end
        result.effects = result.effects or {}
        for _, effect in ipairs(window_effects(close_overlays({}))) do
            result.effects[#result.effects + 1] = effect
        end
        return result
    end

    local function switch_workspace(event, target)
        if target < 1 or target > workspace_limit then
            return { consume = true }
        end
        current_workspace = target
        local actions = {}
        for _, window in ipairs(event.windows or {}) do
            local show = window_workspace(window) == target and not window_minimized(window)
            if show then
                start_window_animation(window.id, "restore", 170, 0.0, 1.0, 10, 0)
            end
            actions[#actions + 1] = {
                id = window.id,
                visible = show,
                animate = show,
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
            actions[#actions + 1] = {
                id = top.id,
                visible = true,
                focus = true,
                raise = true,
                animate = true,
            }
        else
            -- Focus the root so a hidden client does not keep keyboard focus.
            actions[#actions + 1] = { id = 0, focus = true }
        end
        return { consume = true, effects = window_effects(close_overlays(actions)) }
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
        start_window_animation(target.id, "restore", 170, 0.0, 1.0, 10, 0)
        return {
            consume = true,
            effects = window_effects({ {
                id = target.id,
                visible = true,
                focus = true,
                raise = true,
                animate = true,
                set = { minimized = false },
            } }),
        }
    end

    local function toggle_maximize(event, target)
        target = target or focused_window(event)
        if target == nil then
            return { consume = true }
        end
        local id = target.id
        local from_rect = {
            x = target.rect.x,
            y = target.rect.y,
            width = target.rect.width,
            height = target.rect.height,
        }
        local action = { id = id, visible = true, focus = true, raise = true, animate = true }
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
        start_window_animation(id, "snap", 120, 0.86, 1.0, 0, 0, from_rect, action.rect)
        return { consume = true, effects = window_effects({ action }) }
    end

    -- Fullscreen is a Lua policy like maximize: the engine only mirrors the
    -- attribute into the xdg configure and keeps the window above the shell.
    local function toggle_fullscreen(event, target)
        target = target or focused_window(event)
        if target == nil then
            return { consume = true }
        end
        local from_rect = {
            x = target.rect.x,
            y = target.rect.y,
            width = target.rect.width,
            height = target.rect.height,
        }
        local action = {
            id = target.id,
            visible = true,
            focus = true,
            raise = true,
            animate = true,
        }
        if window_fullscreen(target) then
            local restored = parse_rect(window_attribute(target, "fullscreen_restore", ""))
            if restored then
                action.rect = restored
            end
            action.set = { fullscreen = false, fullscreen_restore = "" }
        else
            -- Leaving a maximized window goes straight back to its original
            -- floating rect, not to the intermediate maximized geometry.
            local saved = window_maximized(target)
                and window_attribute(target, "restore_rect", "")
                or format_rect(target.rect)
            action.rect = {
                x = 0,
                y = 0,
                width = event.screen.width,
                height = event.screen.height,
            }
            action.set = {
                fullscreen = true,
                fullscreen_restore = saved,
                maximized = false,
                restore_rect = "",
            }
        end
        start_window_animation(
            target.id,
            "snap",
            120,
            0.86,
            1.0,
            0,
            0,
            from_rect,
            action.rect
        )
        return { consume = true, effects = window_effects({ action }) }
    end

    local function minimize_window(event, target)
        target = target or focused_window(event)
        if target == nil then
            return { consume = true }
        end
        start_window_animation(target.id, "minimize", 170, 1.0, 0.0, 0, 14)
        local actions = { { id = target.id, animate = true } }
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
        return { consume = true, effects = window_effects(actions) }
    end

    -- Session controls are ordinary scene objects. The button only sets
    -- `session_open`; the menu rows call `wm.session` with one fixed action
    -- name, so the Lua config can never supply a program or argv.
    wm.type("session-button", {
        attributes = {
            { name = "background", kind = "color", default = "#252536" },
            { name = "foreground", kind = "color", default = "#cdd6f4" },
            { name = "accent", kind = "color", default = "#89b4fa" },
        },
        draw = function(self)
            local a = self.attributes
            local w, h = self.rect.width, self.rect.height
            if w < 18 or h < 12 then
                return {}
            end
            local base = a.background or "#252536"
            local active = session_open
            local hovered = session_hover == "button"
            local cmds = {}
            local color = base
            if hovered and not active then
                color = mix_color(base, "#ffffff", 0.07)
            elseif active then
                color = mix_color(base, "#89b4fa", 0.18)
            end
            push_pill(cmds, 0, 0, w, h, color, 0)
            if active then
                push_quad(cmds, 4, 0, math.max(0, w - 8), 1, with_alpha(a.accent or "#89b4fa", 0.7), 1)
            end
            -- Power symbol: a dotted ring with a stem through a gap at the
            -- top. Quads only; no font glyph dependency.
            local cx, cy = w / 2, h / 2
            local radius = math.min(6.5, math.max(4, h / 2 - 6))
            local icon_color = (active or hovered) and (a.accent or "#89b4fa")
                or (a.foreground or "#cdd6f4")
            for index = 1, 11 do
                local angle = index / 12 * 2 * math.pi - math.pi / 2
                push_quad(
                    cmds,
                    cx + math.cos(angle) * radius - 1.5,
                    cy + math.sin(angle) * radius - 1.5,
                    3,
                    3,
                    icon_color,
                    2
                )
            end
            push_quad(cmds, cx - 1, cy - radius - 2.5, 2, radius + 1.5, icon_color, 2)
            return cmds
        end,
        on_pointer_move = function(self, event)
            session_hover = "button"
            return { consume = true }
        end,
        on_pointer_leave = function(self, event)
            if session_hover == "button" then
                session_hover = nil
            end
            return {}
        end,
        on_click = function(self, event)
            local windows = close_launcher({})
            if session_open then
                return { consume = true, effects = window_effects(close_session_menu(windows)) }
            end
            session_open = true
            session_closing = false
            start_animation("session", 150, 0.0, 1.0, -8, 0)
            if session_menu_id ~= nil then
                windows[#windows + 1] = {
                    id = session_menu_id,
                    visible = true,
                    animate = true,
                }
            end
            return { consume = true, effects = window_effects(windows) }
        end,
    })

    wm.type("session-menu", {
        attributes = {
            { name = "background", kind = "color", default = "#1b1b2a" },
            { name = "foreground", kind = "color", default = "#cdd6f4" },
            { name = "muted", kind = "color", default = "#7f849c" },
            { name = "accent", kind = "color", default = "#89b4fa" },
            { name = "border_color", kind = "color", default = "#3a3a55" },
            { name = "font_size", kind = "float", default = 12 },
        },
        draw = function(self)
            local a = self.attributes
            local w, h = self.rect.width, self.rect.height
            if w < 80 or h < 60 then
                return {}
            end
            local size = math.max(9, math.floor(a.font_size or 12))
            local header_size = math.max(9, size - 1)
            local cmds = {}
            push_quad(cmds, 4, 6, w, h, "#00000040", -2)
            push_quad(cmds, 1, 2, w, h, "#0000002a", -1)
            push_quad(cmds, 0, 0, w, h, a.background or "#1b1b2a", 0)
            push_quad(cmds, 0, 0, w, 1, a.border_color or "#3a3a55", 1)
            push_quad(cmds, 0, h - 1, w, 1, a.border_color or "#3a3a55", 1)
            push_quad(cmds, 0, 0, 1, h, a.border_color or "#3a3a55", 1)
            push_quad(cmds, w - 1, 0, 1, h, a.border_color or "#3a3a55", 1)

            push_quad(
                cmds,
                session_metrics.padding,
                math.floor((session_metrics.header_height - header_size) / 2),
                3,
                header_size,
                a.accent or "#89b4fa",
                2
            )
            cmds[#cmds + 1] = {
                text = "SESSION",
                x = session_metrics.padding + 10,
                y = math.floor((session_metrics.header_height - header_size) / 2),
                size = header_size,
                color = a.muted or "#7f849c",
                z = 2,
            }
            push_quad(
                cmds,
                session_metrics.padding,
                session_metrics.header_height - 1,
                w - session_metrics.padding * 2,
                1,
                "#ffffff12",
                1
            )

            local dot_colors = {
                logout = "#a6e3a1",
                reboot = "#fab387",
                poweroff = "#f38ba8",
                suspend = "#89b4fa",
            }
            for index, row in ipairs(session_rows(self)) do
                if session_pressed == index then
                    push_pill(cmds, row.x, row.y, row.width, row.height, "#ffffff1c", 1)
                elseif session_hover == index then
                    push_pill(cmds, row.x, row.y, row.width, row.height, "#ffffff10", 1)
                end
                local dot = dot_colors[row.entry.action] or (a.accent or "#89b4fa")
                push_quad(
                    cmds,
                    row.x + 8,
                    row.y + row.height / 2 - 2,
                    4,
                    4,
                    dot,
                    2
                )
                cmds[#cmds + 1] = {
                    text = row.entry.label,
                    x = row.x + 20,
                    y = row.y + math.floor((row.height - size) / 2),
                    size = size,
                    color = a.foreground or "#cdd6f4",
                    z = 2,
                }
            end

            push_quad(
                cmds,
                session_metrics.padding,
                h - session_metrics.footer_height,
                w - session_metrics.padding * 2,
                1,
                "#ffffff0c",
                1
            )
            cmds[#cmds + 1] = {
                text = wm_version ~= "" and ("OuroborosWM " .. wm_version) or "OuroborosWM",
                x = session_metrics.padding + 2,
                y = h - session_metrics.footer_height + 6,
                size = 9,
                color = a.muted or "#7f849c",
                z = 2,
            }
            return cmds
        end,
        on_frame = function(self, event)
            local anim, done = step_animation("session", event.dt_ms)
            if not done then
                return {
                    present = {
                        opacity = anim.alpha,
                        y = anim.dy,
                        rect = anim.rect,
                    },
                }
            end
            animations["session"] = nil
            if session_closing then
                session_closing = false
                local windows = {}
                if session_menu_id ~= nil then
                    windows[#windows + 1] = { id = session_menu_id, visible = false }
                end
                return { effects = window_effects(windows), stop = true }
            end
            return false
        end,
        on_pointer_move = function(self, event)
            local x, y = event.local_x, event.local_y
            session_hover = nil
            for index, row in ipairs(session_rows(self)) do
                if x >= row.x and x < row.x + row.width
                    and y >= row.y and y < row.y + row.height then
                    session_hover = index
                    break
                end
            end
            return { consume = true }
        end,
        on_pointer_leave = function(self, event)
            session_hover = nil
            session_pressed = nil
            return {}
        end,
        on_pointer_down = function(self, event)
            local x, y = event.local_x, event.local_y
            session_pressed = nil
            for index, row in ipairs(session_rows(self)) do
                if x >= row.x and x < row.x + row.width
                    and y >= row.y and y < row.y + row.height then
                    session_pressed = index
                    session_hover = index
                    break
                end
            end
            return { consume = true }
        end,
        on_pointer_up = function(self, event)
            -- Keep `session_pressed` for `on_click`; it is the release that
            -- decides whether the action still applies. A release outside the
            -- object produces no click, and the next press overwrites it.
            return { consume = true }
        end,
        -- Power actions fire on release, and only when the release is still on
        -- the row that was pressed. A drag away cancels the action.
        on_click = function(self, event)
            local x, y = event.local_x, event.local_y
            local pressed = session_pressed
            session_pressed = nil
            if pressed == nil then
                return { consume = true }
            end
            local rows = session_rows(self)
            local row = rows[pressed]
            if row == nil then
                return { consume = true }
            end
            if x < row.x or x >= row.x + row.width or y < row.y or y >= row.y + row.height then
                return { consume = true }
            end
            session_hover = nil
            wm.session(row.entry.action)
            return { consume = true, effects = window_effects(close_session_menu({})) }
        end,
    })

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
            -- `ctx.all_windows` includes minimized/hidden clients; the taskbar
            -- is the restore path, so it filters by workspace instead of by
            -- draw visibility. Older configs without `all_windows` fall back.
            local windows = {}
            for _, window in ipairs(ctx.all_windows or ctx.windows or {}) do
                if window_workspace(window) == current_workspace then
                    windows[#windows + 1] = window
                end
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
                    local minimized = window_minimized(window)
                    local hovered = taskbar_hover == window.id
                    local fill
                    if active then
                        fill = a.active_background or "#313248"
                    elseif minimized then
                        fill = hovered and "#242436" or "#1b1b2a"
                    else
                        fill = hovered and "#2a2a3e" or (a.background or "#202031")
                    end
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
                        push_quad(
                            cmds,
                            dot_x,
                            dot_y,
                            dot,
                            dot,
                            active and accent or (minimized and "#5c5c70" or "#8a8a9e"),
                            2
                        )
                    end
                    if cell >= 44 then
                        local dot = math.min(6, math.max(3, cell / 12))
                        cmds[#cmds + 1] = {
                            text = fit_text(window_label(window), cell - 30, size),
                            x = x + 10 + dot + 8,
                            y = math.max(0, pill_y + (pill_height - size) / 2),
                            size = size,
                            color = active
                                and (a.foreground or "#cdd6f4")
                                or (minimized and "#8a8a9e" or "#a6adc8"),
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
            session_hover = nil
            return { consume = true }
        end,
        on_pointer_leave = function(self, event)
            taskbar_hover = nil
            return {}
        end,
        on_pointer_down = function(self, event)
            local x = event.local_x
            for _, item in ipairs(taskbar_items) do
                if x >= item.x and x < item.x + item.width then
                    taskbar_hover = item.id
                    session_hover = nil
                    start_window_animation(item.id, "restore", 170, 0.0, 1.0, 10, 0)
                    return {
                        consume = true,
                        effects = window_effects(close_overlays({ {
                            id = item.id,
                            visible = true,
                            focus = true,
                            raise = true,
                            animate = true,
                            set = { minimized = false },
                        } })),
                    }
                end
            end
            -- Empty list space is still "outside" both menus.
            if launcher_open or session_open then
                return { consume = true, effects = window_effects(close_overlays({})) }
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
    -- Full-output hit catcher under the launcher card. The visual scrim is
    -- drawn by the launcher itself, but a click outside the card must land on
    -- this object instead of a client behind the modal.
    wm.type("launcher-scrim", {
        draw = function(self)
            return {}
        end,
        on_pointer_down = function(self, event)
            return { consume = true }
        end,
        on_pointer_up = function(self, event)
            return { consume = true }
        end,
        on_click = function(self, event)
            return { consume = true, effects = window_effects(close_launcher({})) }
        end,
    })

    wm.type("launcher", {
        attributes = {
            { name = "item_height", kind = "int", default = 46 },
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
            -- A short accent underline anchors the header without a second
            -- widget; the footer gets a matching hairline.
            push_quad(cmds, padding, title_height - 1, 44, 2, with_alpha(a.accent or "#89b4fa", 0.75), 1)
            push_quad(cmds, padding, height - footer_height - 1, width - padding * 2, 1, "#ffffff10", 1)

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
            local entries = launcher_filtered(launcher_query)
            local count = #entries
            local total = #launcher_apps
            local count_label = launcher_query ~= ""
                and string.format("%d / %d", count, total)
                or string.format("%d apps", count)
            local count_size = 10
            cmds[#cmds + 1] = {
                text = count_label,
                x = width - padding - approximate_text_width(count_label, count_size),
                y = 24,
                size = count_size,
                color = a.hint_color or "#6c7086",
                z = 2,
            }

            -- Rofi-style vertical list. Scrolling is a viewport over the
            -- filtered list; `launcher_scroll` is zero-based, selection is
            -- one-based, and pointer hitboxes store the absolute index.
            local inner = math.max(0, width - padding * 2)
            local row_height = math.max(30, a.item_height or launcher_metrics.item_height)
            local row_gap = gap
            local visible = math.min(launcher_rows(), count)
            local start_y = title_height + 4
            if launcher_index < 1 then
                launcher_index = 1
            elseif count > 0 and launcher_index > count then
                launcher_index = count
            end
            clamp_launcher_scroll()
            if count == 0 then
                cmds[#cmds + 1] = {
                    text = "No matching apps",
                    x = padding,
                    y = title_height + 18,
                    size = 12,
                    color = a.hint_color or "#6c7086",
                    z = 2,
                }
            else
                for index = launcher_scroll + 1,
                    math.min(count, launcher_scroll + visible) do
                    local result = entries[index]
                    local app = result.entry
                    local row_y = start_y
                        + (index - launcher_scroll - 1) * (row_height + row_gap)
                    local hovered = launcher_hover == index
                    local selected = launcher_index == index
                    local pressed = launcher_pressed == index
                    if selected or hovered or pressed then
                        local fill = pressed and with_alpha(a.accent or "#89b4fa", 0.26)
                            or (selected and "#363653" or "#2f2f47")
                        push_rounded(cmds, padding, row_y, inner, row_height, 6, fill, 2)
                        push_quad(
                            cmds,
                            padding,
                            row_y + 4,
                            2,
                            math.max(0, row_height - 8),
                            with_alpha(a.accent or "#89b4fa", pressed and 1.0 or 0.85),
                            3
                        )
                    end

                    local tile = math.min(28, math.max(20, row_height - 12))
                    local tile_x = padding + 8
                    local tile_y = row_y + (row_height - tile) / 2
                    push_rounded(
                        cmds,
                        tile_x,
                        tile_y,
                        tile,
                        tile,
                        5,
                        selected and with_alpha(a.accent or "#89b4fa", 0.18)
                            or "#ffffff12",
                        3
                    )
                    local icon_name = launcher_icon_name(app)
                    if icon_name ~= nil then
                        local icon_size = tile - 6
                        cmds[#cmds + 1] = {
                            image = icon_name,
                            x = tile_x + (tile - icon_size) / 2,
                            y = tile_y + (tile - icon_size) / 2,
                            width = icon_size,
                            height = icon_size,
                            z = 4,
                        }
                    else
                        local letter = string.upper(string.sub(app.name or "?", 1, 1))
                        cmds[#cmds + 1] = {
                            text = letter,
                            x = tile_x + (tile - approximate_text_width(letter, 13)) / 2,
                            y = tile_y + math.max(0, (tile - 13) / 2 - 1),
                            size = 13,
                            color = a.accent or "#89b4fa",
                            z = 4,
                        }
                    end

                    local text_x = tile_x + tile + 10
                    local text_width = math.max(1, padding + inner - text_x - 8)
                    local name = fit_text(app.name or app.id or "?", text_width, size + 1)
                    cmds[#cmds + 1] = {
                        text = name,
                        x = text_x,
                        y = row_y + 7,
                        size = size + 1,
                        color = a.foreground or "#cdd6f4",
                        z = 4,
                    }
                    local subtitle = app.comment
                    if subtitle == nil or subtitle == "" then
                        subtitle = table.concat(app.command or {}, " ")
                    end
                    subtitle = fit_text(subtitle or "", text_width, size - 3)
                    cmds[#cmds + 1] = {
                        text = subtitle,
                        x = text_x,
                        y = row_y + row_height - 15,
                        size = math.max(8, size - 3),
                        color = a.hint_color or "#6c7086",
                        z = 4,
                    }
                    launcher_items[#launcher_items + 1] = {
                        x = padding,
                        y = row_y,
                        width = inner,
                        height = row_height,
                        absolute = index,
                        app = app,
                    }
                end
            end

            -- Footer doubles as the search field and shortcut documentation.
            -- Typing is handled by `wm.global`; the launcher itself only
            -- renders the current query.
            local footer_text
            if launcher_query ~= "" then
                footer_text = "Search: " .. launcher_query
                    .. "  ·  Enter opens  ·  Esc clears"
            else
                footer_text = "Type to search  ·  arrows move  ·  Enter opens"
            end
            cmds[#cmds + 1] = {
                text = fit_text(footer_text, width - padding * 2, 9),
                x = padding,
                y = height - footer_height + 6,
                size = 9,
                color = a.hint_color or "#6c7086",
                z = 2,
            }
            return cmds
        end,
        on_frame = function(self, event)
            local anim, done = step_animation("launcher", event.dt_ms)
            if not done then
                return { present = { opacity = anim.alpha, y = anim.dy } }
            end
            animations["launcher"] = nil
            if launcher_closing then
                launcher_closing = false
                local windows = {}
                if launcher_id ~= nil then
                    windows[#windows + 1] = { id = launcher_id, visible = false }
                end
                if launcher_scrim_id ~= nil then
                    windows[#windows + 1] = { id = launcher_scrim_id, visible = false }
                end
                return { effects = window_effects(windows), stop = true }
            end
            return false
        end,
        on_pointer_move = function(self, event)
            local found = nil
            for _, item in ipairs(launcher_items) do
                if event.local_x >= item.x and event.local_x < item.x + item.width
                    and event.local_y >= item.y and event.local_y < item.y + item.height then
                    found = item.absolute
                    break
                end
            end
            launcher_hover = found
            if found ~= nil then
                launcher_index = found
            end
            taskbar_hover = nil
            return { consume = true }
        end,
        on_pointer_leave = function(self, event)
            launcher_hover = nil
            return {}
        end,
        on_pointer_down = function(self, event)
            launcher_pressed = nil
            for _, item in ipairs(launcher_items) do
                if event.local_x >= item.x and event.local_x < item.x + item.width
                    and event.local_y >= item.y and event.local_y < item.y + item.height then
                    launcher_pressed = item.absolute
                    launcher_index = item.absolute
                    break
                end
            end
            return { consume = true }
        end,
        on_pointer_up = function(self, event)
            launcher_pressed = nil
            return { consume = true }
        end,
        -- Launch on click, not on press: the row gets a visible pressed state
        -- and a drag off the item cancels the launch. Enter uses the same
        -- selected entry through `launcher_index`.
        on_click = function(self, event)
            local launched = false
            for _, item in ipairs(launcher_items) do
                if event.local_x >= item.x and event.local_x < item.x + item.width
                    and event.local_y >= item.y and event.local_y < item.y + item.height then
                    launched = launch_launcher_entry(item.app)
                    break
                end
            end
            launcher_pressed = nil
            if not launched then
                -- Clicks on the title/padding keep the modal open.
                return { consume = true }
            end
            return { consume = true, effects = window_effects(close_launcher({})) }
        end,
    })

    wm.behavior("window", {
        draw = function(self)
            local a = self.attributes
            local w, h = self.rect.width, self.rect.height
            local th = math.max(0, math.min(a.title_height or TITLEBAR_HEIGHT, h))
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
                -- Strips stop exactly at `th`; the separator is the only
                -- horizontal rule, so nothing crosses the title text.
                for _, strip in ipairs(gradient_rects(0, 0, w, th, top, bottom, 2, 4)) do
                    cmds[#cmds + 1] = strip
                end
                if th >= 1 then
                    push_quad(cmds, 0, th - 1, w, 1, focused and "#00000090" or "#00000066", 2)
                end

                local accent = app_accent(a, "window")
                if not focused then
                    accent = "#5a5a72"
                end
                local accent_height = math.min(14, math.max(0, th - 8))
                push_quad(
                    cmds,
                    10,
                    math.max(0, math.floor((th - accent_height) / 2)),
                    3,
                    accent_height,
                    accent,
                    3
                )

                local label = a.app_id
                if label == nil or label == "" then
                    label = a.title
                end
                if label == nil or label == "" then
                    label = "Window"
                end
                local buttons = window_buttons(self)
                local label_right = buttons[1] ~= nil and (buttons[1].x - 10) or (w - 10)
                local label_x = 20
                local label_width = math.max(0, label_right - label_x)
                local size = math.min(TITLEBAR_TEXT_SIZE, math.max(1, th - 8))
                local title_color = a.title_color or "#cdd6f4"
                if not focused then
                    title_color = mix_color(title_color, "#20202e", 0.45)
                end
                cmds[#cmds + 1] = {
                    text = fit_text(label, label_width, size),
                    x = label_x,
                    y = math.max(0, math.floor((th - size) / 2)),
                    size = size,
                    color = title_color,
                    z = 3,
                }

                local icon_colors = {
                    minimize = focused and "#f9e2af" or "#7f849c",
                    maximize = focused and "#a6e3a1" or "#7f849c",
                    close = focused and "#f38ba8" or "#8a6d7c",
                }
                for _, button in ipairs(buttons) do
                    -- Ghost plates: the close control gets a translucent red
                    -- plate so it is discoverable, the other two a faint
                    -- neutral one. Hover/press feedback is Lua state filled by
                    -- `on_pointer_move`/`on_pointer_down`; the geometry still
                    -- comes from `window_buttons`, so draw and hitbox agree.
                    local hovered = window_button_hover ~= nil
                        and window_button_hover.id == self.id
                        and window_button_hover.kind == button.kind
                    local pressed = window_button_pressed ~= nil
                        and window_button_pressed.id == self.id
                        and window_button_pressed.kind == button.kind
                    if focused or hovered or pressed then
                        local plate = button.kind == "close" and "#f38ba82e" or "#ffffff10"
                        if pressed then
                            plate = button.kind == "close" and "#f38ba866" or "#ffffff2e"
                        elseif hovered then
                            plate = button.kind == "close" and "#f38ba84a" or "#ffffff1f"
                        end
                        push_pill(
                            cmds,
                            button.x,
                            button.y,
                            button.width,
                            button.height,
                            plate,
                            3
                        )
                    end
                    local icon_color = icon_colors[button.kind]
                    if hovered or pressed then
                        icon_color = button.kind == "close" and "#ffb4c8" or "#ffffff"
                    end
                    push_window_icon(cmds, button, icon_color, 3)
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
                cmds[#cmds + 1] = { x = 0, y = 0, width = w, height = bw, color = color, z = 3 }
                cmds[#cmds + 1] = { x = 0, y = h - bw, width = w, height = bw, color = color, z = 3 }
                cmds[#cmds + 1] = { x = 0, y = 0, width = bw, height = h, color = color, z = 3 }
                cmds[#cmds + 1] = { x = w - bw, y = 0, width = bw, height = h, color = color, z = 3 }
            end
            return cmds
        end,
        on_frame = function(self, event)
            local key = window_key(self.id)
            local anim, done = step_animation(key, event.dt_ms)
            if not done then
                return { present = { opacity = anim.alpha, y = anim.dy } }
            end
            animations[key] = nil
            if anim ~= nil and anim.kind == "close" then
                window_close_allowed[self.id] = true
                return {
                    effects = { wm.effect.close(self.id) },
                    stop = true,
                }
            end
            if anim ~= nil and anim.kind == "minimize" then
                return {
                    effects = window_effects({ {
                        id = self.id,
                        visible = false,
                        set = { minimized = true },
                    } }),
                    stop = true,
                }
            end
            return { stop = true }
        end,
        on_window_open = function(self, event)
            start_window_animation(self.id, "open", 160, 0.0, 1.0, 14, 0)
            return {
                effects = {
                    wm.effect.window(self.id, {
                        rect = place_window(event, self),
                        visible = true,
                        focus = true,
                        raise = true,
                        animate = true,
                        set = {
                            workspace = current_workspace,
                            minimized = false,
                            maximized = false,
                            fullscreen = false,
                            restore_rect = "",
                            fullscreen_restore = "",
                        },
                    }),
                    wm.effect.request_frame(self.id),
                },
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
            return { effects = window_effects(actions) }
        end,
        -- Close is also animated in Lua. The first request is vetoed and
        -- starts a fade; `on_frame` asks for the real close when the fade
        -- finishes. `window_close_allowed` prevents the veto from looping.
        on_window_close_request = function(self, event)
            if window_close_allowed[self.id] then
                return nil
            end
            local key = window_key(self.id)
            local anim = animations[key]
            if anim ~= nil and anim.kind == "close" then
                return { consume = true }
            end
            start_window_animation(self.id, "close", 130, 1.0, 0.0, 0, 10)
            return { consume = true, effects = { wm.effect.request_frame(self.id) } }
        end,
        -- Client-initiated minimize (e.g. X11 WM_CHANGE_STATE). Policy lives
        -- here, not in Rust: reuse the same action as Alt+F9 / titlebar.
        on_window_minimize_request = function(self, event)
            return minimize_window(event, self)
        end,
        -- Client-requested interactive move/resize (xdg_toplevel.move/resize).
        -- The client keeps its pressed button; Rust routes the following
        -- pointer moves to this object and ends the capture on release.
        on_window_move_request = function(self, event)
            window_drag = {
                id = self.id,
                mode = "move",
                start_x = event.x,
                start_y = event.y,
                rect = self.rect,
            }
            return dismiss_launcher({
                consume = true,
                effects = {
                    wm.effect.capture(self.id, true),
                    wm.effect.focus(self.id),
                    wm.effect.raise(self.id),
                },
            })
        end,
        on_window_resize_request = function(self, event)
            local edges = event.edges or ""
            window_drag = {
                id = self.id,
                mode = "resize",
                left = edges:find("left", 1, true) ~= nil,
                right = edges:find("right", 1, true) ~= nil,
                top = edges:find("top", 1, true) ~= nil,
                bottom = edges:find("bottom", 1, true) ~= nil,
                start_x = event.x,
                start_y = event.y,
                rect = self.rect,
            }
            return dismiss_launcher({
                consume = true,
                effects = {
                    wm.effect.capture(self.id, true),
                    wm.effect.focus(self.id),
                    wm.effect.raise(self.id),
                },
            })
        end,
        on_pointer_down = function(self, event)
            local a = self.attributes
            local r = self.rect
            local x, y = event.local_x, event.local_y
            taskbar_hover = nil
            session_hover = nil
            local grip = math.max(6, math.min(a.resize_grip or 16, r.width / 4, r.height / 4))
            local left = x < grip
            local right = (not left) and x >= r.width - grip
            local bottom = y >= r.height - grip
            local title = math.max(0, math.min(a.title_height or 24, r.height))

            local button = window_button_at(self, x, y)
            if button ~= nil then
                window_drag = nil
                -- Press only arms the control; the action fires on
                -- `on_click` so a drag off the button cancels it.
                window_button_pressed = { id = self.id, kind = button.kind }
                return dismiss_launcher({
                    consume = true,
                    effects = { wm.effect.focus(self.id), wm.effect.raise(self.id) },
                })
            end
            window_button_pressed = nil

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
                    effects = {
                        wm.effect.capture(self.id, true),
                        wm.effect.focus(self.id),
                        wm.effect.raise(self.id),
                    },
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
                    effects = {
                        wm.effect.capture(self.id, true),
                        wm.effect.focus(self.id),
                        wm.effect.raise(self.id),
                    },
                })
            end
            -- Client content: focus/raise, but let the press reach the surface.
            return dismiss_launcher({
                effects = { wm.effect.focus(self.id), wm.effect.raise(self.id) },
            })
        end,
        on_pointer_move = function(self, event)
            local d = window_drag
            if d == nil or d.id ~= self.id then
                -- Moving from a taskbar pill into a client window must not leave
                -- the pill highlighted: this handler is the only event that
                -- arrives when the pointer crosses onto a surface.
                taskbar_hover = nil
                launcher_hover = nil
                session_hover = nil
                window_button_hover = nil
                local button = window_button_at(self, event.local_x, event.local_y)
                if button ~= nil then
                    window_button_hover = { id = self.id, kind = button.kind }
                    return { consume = true }
                end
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
                if d.top then
                    h = math.max(48, r.height - dy)
                    y = r.y + r.height - h
                end
            end
            return {
                consume = true,
                effects = {
                    wm.effect.rect(self.id, { x = x, y = y, width = w, height = h }),
                },
            }
        end,
        on_pointer_leave = function(self, event)
            if window_button_hover ~= nil and window_button_hover.id == self.id then
                window_button_hover = nil
            end
            taskbar_hover = nil
            launcher_hover = nil
            session_hover = nil
            return {}
        end,
        on_double_click = function(self, event)
            local title_height = math.max(0, math.min(
                tonumber(self.attributes.title_height) or 30,
                self.rect.height
            ))
            if event.local_y < title_height
                and window_button_at(self, event.local_x, event.local_y) == nil then
                return toggle_maximize(event, self)
            end
            return false
        end,
        on_pointer_up = function(self, event)
            if window_drag ~= nil and window_drag.id == self.id then
                window_drag = nil
                window_button_pressed = nil
                return { consume = true }
            end
            if window_button_pressed ~= nil and window_button_pressed.id == self.id then
                local button = window_button_at(self, event.local_x, event.local_y)
                if button == nil or button.kind ~= window_button_pressed.kind then
                    window_button_pressed = nil
                end
                return { consume = true }
            end
            return false
        end,
        -- Titlebar controls act on release. `window_button_pressed` was armed
        -- by `on_pointer_down`; the engine only sends `click` when the release
        -- stayed on this object, and the hit check rejects a drag off the icon.
        on_click = function(self, event)
            local pressed = window_button_pressed
            window_button_pressed = nil
            if pressed == nil or pressed.id ~= self.id then
                return false
            end
            local button = window_button_at(self, event.local_x, event.local_y)
            if button == nil or button.kind ~= pressed.kind then
                return { consume = true }
            end
            if button.kind == "minimize" then
                return dismiss_launcher(minimize_window(event, self))
            elseif button.kind == "maximize" then
                return dismiss_launcher(toggle_maximize(event, self))
            end
            return dismiss_launcher({
                consume = true,
                effects = { wm.effect.close(self.id) },
            })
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
            -- Escape dismisses any open overlay even with no modifier. It is
            -- consumed only while a dropdown/menu is open.
            if key == 1 and session_open then
                return { consume = true, effects = window_effects(close_overlays({})) }
            end
            -- Super (left/right) is a modifier. Do not toggle the launcher on
            -- press: wait for the release and only open it when no other key
            -- was used in the chord.
            if key == 125 or key == 126 then
                super_down = true
                super_used = false
                return { consume = true }
            end
            if super_down then
                super_used = true
            end
            -- While the launcher is open it owns the keyboard: typing filters,
            -- arrows move the selection, Enter launches and Backspace edits.
            if launcher_open then
                if key == 1 then
                    if launcher_query ~= "" then
                        launcher_query = ""
                        launcher_index = 1
                        launcher_scroll = 0
                    else
                        return { consume = true, effects = window_effects(close_launcher({})) }
                    end
                    return { consume = true }
                end
                if key == 14 then
                    if #launcher_query > 0 then
                        launcher_query = launcher_query:sub(1, -2)
                        launcher_index = 1
                        launcher_scroll = 0
                    end
                    return { consume = true }
                end
                if key == 28 or key == 96 then
                    local result = launcher_filtered(launcher_query)[launcher_index]
                    local entry = result and result.entry or nil
                    if launch_launcher_entry(entry) then
                        return { consume = true, effects = window_effects(close_launcher({})) }
                    end
                    return { consume = true }
                end
                local count = clamp_launcher_index()
                if count > 0 then
                    local page = math.max(1, launcher_rows())
                    if key == 103 then
                        launcher_index = math.max(1, launcher_index - 1)
                    elseif key == 108 then
                        launcher_index = math.min(count, launcher_index + 1)
                    elseif key == 105 then
                        launcher_index = math.max(1, launcher_index - page)
                    elseif key == 106 then
                        launcher_index = math.min(count, launcher_index + page)
                    elseif key == 15 then
                        launcher_index = event.shift
                            and math.max(1, launcher_index - 1)
                            or math.min(count, launcher_index + 1)
                    elseif key == 102 then
                        launcher_index = 1
                    elseif key == 107 then
                        launcher_index = count
                    end
                    launcher_follow_selection()
                end
                -- The compositor resolves `event.text` through xkb, so this
                -- follows the active keyboard layout instead of a US evdev map.
                local text = event.text
                if text ~= nil and text ~= "" and #launcher_query < 64 then
                    launcher_query = launcher_query .. text
                    launcher_index = 1
                    launcher_scroll = 0
                    clamp_launcher_index()
                end
                return { consume = true }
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
                    return { consume = true, effects = { wm.effect.close(target.id) } }
                end
                return false
            end
            if key == 68 then
                return toggle_maximize(event)
            end
            if key == 87 then
                return toggle_fullscreen(event)
            end
            if key == 67 then
                return minimize_window(event)
            end
            return false
        end,
        on_key_up = function(event)
            local key = event.key
            if key == 125 or key == 126 then
                local toggle = super_down and not super_used
                super_down = false
                super_used = false
                if toggle then
                    local windows = close_session_menu({})
                    return {
                        consume = true,
                        effects = window_effects(set_launcher(windows, not launcher_open)),
                    }
                end
                return { consume = true }
            end
            if super_down then
                super_used = true
            end
            return false
        end,
        -- Three- and four-finger swipes drive shell policy. The `begin` claim
        -- is what routes the rest of the sequence to Lua; an unclaimed gesture
        -- (pinch, two-finger swipe) is forwarded to the focused client.
        -- Up maximizes the focused window, down minimizes it; horizontal
        -- swipes switch workspaces. The threshold scales with output height,
        -- so the same gesture feels equal on 1080p and 1600p panels.
        on_gesture = function(event)
            if event.gesture ~= "swipe" or event.fingers < 3 then
                return false
            end
            if event.phase == "begin" then
                gesture_dx = 0
                gesture_dy = 0
                gesture_fingers = event.fingers
                gesture_claimed = true
                return { consume = true }
            end
            if not gesture_claimed or event.fingers ~= gesture_fingers then
                return false
            end
            if event.phase == "update" then
                gesture_dx = gesture_dx + (event.dx or 0)
                gesture_dy = gesture_dy + (event.dy or 0)
                return { consume = true }
            end
            gesture_claimed = false
            if event.cancelled then
                return { consume = true }
            end
            local height = (event.screen and event.screen.height) or 1080
            local threshold = math.max(120, math.min(260, height * 0.14))
            if math.abs(gesture_dy) >= threshold
                and math.abs(gesture_dy) > math.abs(gesture_dx) then
                local focused = focused_window(event)
                if focused == nil then
                    return { consume = true }
                end
                if gesture_dy < 0 then
                    return toggle_maximize(event, focused)
                end
                return minimize_window(event, focused)
            end
            if math.abs(gesture_dx) >= threshold
                and math.abs(gesture_dx) >= math.abs(gesture_dy) then
                local step = gesture_dx < 0 and 1 or -1
                return switch_workspace(event, current_workspace + step)
            end
            return { consume = true }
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
        -- 30 px titlebar with 20 px controls on one baseline; the title text
        -- is centered and truncated before the control cluster.
        title_height = 30,
        -- Client content starts below the 30 px titlebar and inside the border.
        content_inset = { top = 30, right = 2, bottom = 2, left = 2 },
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
    -- Shader tunables live in the same cascade as colors and sizes. Edit the
    -- values here or through the inspector; `sea.frag` reads them in this
    -- order from the material's `parameters` list.
    wm.style("theme", "desktop", {
        -- The water is low-frequency, so half resolution is visually
        -- indistinguishable and cuts the procedural shader cost roughly 4x.
        shader_scale = 0.5,
        shader = {
            speed = 1.0,
            scale = 3.4,
            warp = 0.62,
            foam = 1.25,
            glint = 0.18,
            vignette = 0.55,
            contrast = 1.05,
        },
    })

    -- Full-output scene object below client windows. Two jobs: it draws the
    -- vignette over the builtin wallpaper, and it gives empty desktop clicks a
    -- target so "click outside" can dismiss the launcher. It is not a
    -- privileged layer: the same object API and hit-testing apply.
    -- Trail samples for the desktop wake shader. Each sample carries its own
    -- remaining lifetime so rings keep expanding behind the window after it
    -- stops, instead of staying centred on it and moving along.
    local wake_trail = {}
    local WAKE_LIFETIME_MS = 1000
    local WAKE_SPACING = 16
    local WAKE_POINTS = 20

    wm.type("desktop", {
        attributes = {
            { name = "shader_scale", kind = "float", default = 0.5 },
            { name = "shader", kind = "map", default = {} },
        },
    })
    wm.spawn("desktop", nil, {
        name = "desktop",
        z = -2500,
        rect = {
            x = 0,
            y = 0,
            width = config.desktop.width,
            height = config.desktop.height,
        },
        -- 33 ms ≈ 30 fps. The shader is decorative; wasting a full GPU frame
        -- at 60 Hz for it is unnecessary and heats the iGPU.
        frame_interval = 33,
        draw = function(self, ctx)
            local w = math.max(0, ctx.width or self.rect.width)
            local h = math.max(0, ctx.height or self.rect.height)
            local cmds = {}
            -- Full-output animated sea. The fallback color keeps the desktop
            -- readable if the material failed to register (e.g. no Vulkan).
            cmds[#cmds + 1] = {
                x = 0,
                y = 0,
                width = w,
                height = h,
                color = "#0b1c24",
                material = "sea",
                z = 0,
            }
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

            -- Water wake for every visible client window. A short trail of
            -- previous centres is kept in Lua, so moving a window leaves a
            -- fading wake instead of a ring that follows the window.
            for _, window in ipairs(ctx.windows or {}) do
                local r = window.rect
                if r ~= nil and w > 0 and h > 0 then
                    local current_x = (r.x + r.width / 2) / w
                    local current_y = (r.y + r.height / 2) / h
                    local trail = wake_trail[window.id]
                    if trail == nil then
                        trail = {}
                        wake_trail[window.id] = trail
                    end
                    local last = trail[#trail]
                    local moved = last == nil
                        or math.abs(current_x - last[1]) * w > WAKE_SPACING
                        or math.abs(current_y - last[2]) * h > WAKE_SPACING
                    if moved then
                        trail[#trail + 1] = { current_x, current_y, WAKE_LIFETIME_MS }
                        while #trail > WAKE_POINTS do
                            table.remove(trail, 1)
                        end
                    end
                    for index = 1, #trail - 1 do
                        local previous = trail[index]
                        local current = trail[index + 1]
                        local life = current[3] / WAKE_LIFETIME_MS
                        if life > 0.02 then
                            -- Newest samples leave the brightest rings; each
                            -- sample keeps its own lifetime, so the wake keeps
                            -- expanding behind the window instead of being a
                            -- ring that moves together with it.
                            local strength = life * life * 1.8
                            cmds[#cmds + 1] = {
                                x = 0,
                                y = 0,
                                width = w,
                                height = h,
                                color = "#00000000",
                                material = "wake",
                                params = {
                                    previous[1],
                                    previous[2],
                                    current[1],
                                    current[2],
                                    strength,
                                    16.0,
                                    1.0,
                                    0.0,
                                },
                                z = 1,
                            }
                        end
                    end
                end
            end
            return cmds
        end,
        on_pointer_down = function(self, event)
            if launcher_open or session_open then
                return { consume = true, effects = window_effects(close_overlays({})) }
            end
            return { consume = true }
        end,
        on_pointer_move = function(self, event)
            taskbar_hover = nil
            launcher_hover = nil
            session_hover = nil
            return { consume = true }
        end,
        on_pointer_leave = function(self, event)
            taskbar_hover = nil
            launcher_hover = nil
            session_hover = nil
            return {}
        end,
        -- The sea shader reads time from the renderer push constant, but the
        -- presenter still needs a reason to schedule animation frames.
        -- `frame_interval` above throttles dispatch to ~30 fps; returning true
        -- keeps the object armed until the config is rebuilt.
        on_frame = function(self, event)
            for id, trail in pairs(wake_trail) do
                local kept = {}
                for index = 1, #trail do
                    local point = trail[index]
                    point[3] = point[3] - event.dt_ms
                    if point[3] > 0 then
                        kept[#kept + 1] = point
                    end
                end
                if #kept == 0 then
                    wake_trail[id] = nil
                else
                    wake_trail[id] = kept
                end
            end
            return true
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
            if launcher_open or session_open then
                return { consume = true, effects = window_effects(close_overlays({})) }
            end
            return false
        end,
        -- Moves that reach the panel (over its title, clock or empty space)
        -- clear widget highlights; there is no pointer-leave event.
        on_pointer_move = function(self, event)
            taskbar_hover = nil
            launcher_hover = nil
            session_hover = nil
            return false
        end,
        on_pointer_leave = function(self, event)
            taskbar_hover = nil
            launcher_hover = nil
            session_hover = nil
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
        -- Opening it closes the session dropdown and vice versa.
        on_click = function(self, event)
            local windows = close_session_menu({})
            return { consume = true, effects = window_effects(set_launcher(windows, not launcher_open)) }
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

    -- Far-right power button. It is a normal scene object: the Rust core only
    -- knows the window tree and hit-testing.
    wm.spawn("session-button", panel, {
        name = "session",
        z = 1002,
        rect = slots.session,
        attributes = {
            background = "#252536",
            foreground = "#cdd6f4",
            accent = config.focus.border,
        },
    })

    launcher_scrim_id = wm.spawn("launcher-scrim", nil, {
        name = "launcher-scrim",
        z = 1499,
        visible = false,
        rect = { x = 0, y = 0, width = config.desktop.width, height = config.desktop.height },
    })

    launcher_id = wm.spawn("launcher", nil, {
        name = "launcher",
        z = 1500,
        visible = false,
        rect = launcher_rect(config.desktop.width, config.desktop.height),
        attributes = {
            item_height = launcher_metrics.item_height,
            padding = launcher_metrics.padding,
            background = "#202031",
            foreground = "#cdd6f4",
            accent = config.focus.border,
        },
    })

    -- Session dropdown: hidden by default, anchored under the power button.
    -- The version lives in its footer instead of a floating desktop chip.
    session_menu_id = wm.spawn("session-menu", nil, {
        name = "session-menu",
        z = 1600,
        visible = false,
        rect = session_menu_rect(config.desktop.width, config.desktop.height),
        attributes = {
            background = "#1b1b2a",
            foreground = "#cdd6f4",
            muted = "#7f849c",
            accent = config.focus.border,
            border_color = "#3a3a55",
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

layout_rules["workspace-bar"] = function(object, ctx)
    return place(object, panel_slots(ctx.width).workspaces)
end

layout_rules.taskbar = function(object, ctx)
    return place(object, panel_slots(ctx.width).taskbar)
end

layout_rules.clock = function(object, ctx)
    return place(object, panel_slots(ctx.width).clock)
end

layout_rules["session-button"] = function(object, ctx)
    return place(object, panel_slots(ctx.width).session)
end

layout_rules["session-menu"] = function(object, ctx)
    local slot = session_menu_rect(ctx.width, ctx.height)
    return rect(object, slot.x, slot.y, slot.width, slot.height)
end

layout_rules.launcher = function(object, ctx)
    local slot = launcher_rect(ctx.width, ctx.height)
    return rect(object, slot.x, slot.y, slot.width, slot.height)
end

layout_rules.window = function(object, ctx)
    if object.attributes.fullscreen then
        return rect(object, 0, 0, ctx.width, ctx.height)
    end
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
                if object.visible
                    and not object.attributes.maximized
                    and not object.attributes.fullscreen then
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
