use super::*;

use self::surface::{child_rect, clip_texture, content_source, visible_geometry};
use ouroboroswm_renderer::Vertex;

/// Assets resolved once per scene build and shared by every object.
pub(super) struct SceneAssets<'a> {
    /// Built-in material, used when no custom one applies.
    pub basic: MaterialId,
    /// Registered custom materials; `None` marks a material that failed.
    pub materials: &'a HashMap<String, Option<MaterialId>>,
    /// Ordered parameter names per material, used for style-level `shader`.
    pub material_params: &'a HashMap<String, Vec<String>>,
    /// Uploaded image textures keyed by `wm.image` name.
    pub textures: &'a HashMap<String, Option<TextureId>>,
    /// Declared images, used for aspect-ratio math without a GPU query.
    pub declared: &'a [UiImage],
    /// Names already reported, so a missing asset logs once, not per frame.
    pub warned: &'a RefCell<HashSet<String>>,
}

impl SceneAssets<'_> {
    /// Material for an object background: `material` style or the default.
    fn material(&self, name: Option<&str>) -> MaterialId {
        let Some(name) = name else {
            return self.basic;
        };
        match self.materials.get(name) {
            Some(Some(id)) => *id,
            Some(None) => {
                self.warn_once(
                    &format!("material:{name}"),
                    &format!("material '{name}' failed to register; using the default material"),
                );
                self.basic
            }
            None => {
                self.warn_once(
                    &format!("material:{name}"),
                    &format!("unknown material '{name}'; using the default material"),
                );
                self.basic
            }
        }
    }

    fn image(&self, name: &str) -> Option<TextureId> {
        match self.textures.get(name) {
            Some(Some(texture)) => Some(*texture),
            Some(None) => {
                self.warn_once(
                    &format!("image:{name}"),
                    &format!("image '{name}' failed to upload; skipping it"),
                );
                None
            }
            None => {
                self.warn_once(
                    &format!("image:{name}"),
                    &format!("unknown image '{name}'; declare it with wm.image"),
                );
                None
            }
        }
    }

    fn image_size(&self, name: &str) -> Option<(u32, u32)> {
        self.declared
            .iter()
            .find(|image| image.name == name)
            .map(|image| (image.width, image.height))
    }

    /// Resolves the object's `shader` style for `material_name`.
    ///
    /// A map is read by the ordered parameter names declared in `wm.material`;
    /// an array fills the eight slots positionally. Missing or invalid values
    /// become zero, which keeps one bad style from failing the whole frame.
    fn shader_params(&self, style: &ComputedStyle, material_name: Option<&str>) -> [f32; 8] {
        let Some(value) = style.get("shader") else {
            return [0.0; 8];
        };
        let mut params = [0.0f32; 8];
        match value {
            serde_json::Value::Array(items) => {
                for (slot, item) in params.iter_mut().zip(items) {
                    if let Some(number) = item.as_f64().filter(|number| number.is_finite()) {
                        *slot = number as f32;
                    }
                }
            }
            serde_json::Value::Object(map) => {
                if let Some(names) = material_name.and_then(|name| self.material_params.get(name)) {
                    for (slot, name) in params.iter_mut().zip(names) {
                        if let Some(number) = map
                            .get(name)
                            .and_then(serde_json::Value::as_f64)
                            .filter(|number| number.is_finite())
                        {
                            *slot = number as f32;
                        }
                    }
                } else {
                    for (index, slot) in params.iter_mut().enumerate() {
                        if let Some(number) = map
                            .get(&format!("p{index}"))
                            .and_then(serde_json::Value::as_f64)
                            .filter(|number| number.is_finite())
                        {
                            *slot = number as f32;
                        }
                    }
                }
            }
            _ => {}
        }
        params
    }

    /// Resolution fraction for procedural materials (`shader_scale` style).
    ///
    /// Values below 1.0 render the material into a smaller offscreen target
    /// and composite it with linear filtering. Out-of-range or malformed
    /// values fall back to full resolution.
    fn shader_scale(&self, style: &ComputedStyle) -> f32 {
        style_number(style, "shader_scale")
            .filter(|scale| scale.is_finite())
            .unwrap_or(1.0)
            .clamp(0.25, 1.0)
    }

    fn warn_once(&self, key: &str, message: &str) {
        log_once(self.warned, key, message);
    }
}

impl Workspace {
    pub fn scene(
        &self,
        desktop: &DesktopConfig,
        windows: &[WindowDraw],
        material: MaterialId,
    ) -> Result<Scene, Box<dyn Error>> {
        let mut scene = Scene::new();
        let bounds = Rect::new(0.0, 0.0, desktop.width, desktop.height);
        scene.push(quad(
            bounds,
            Color::from_hex(&desktop.background)?,
            material,
            crate::layer::DESKTOP_BACKGROUND_Z,
        ));

        // The wallpaper is opt-in through `config.desktop.wallpaper`; it sits
        // directly above the opaque desktop colour and below every object.
        if let Some(name) = &desktop.wallpaper {
            if !self.has_image(name) {
                log_once(
                    &self.warned,
                    &format!("image:{name}"),
                    &format!("unknown wallpaper image '{name}'; using the desktop colour"),
                );
            } else if let Some(texture) = self.image_texture(name) {
                scene.push(DrawCommand::Texture {
                    source: None,
                    rect: bounds,
                    texture,
                    tint: Color::WHITE,
                    z: crate::layer::DESKTOP_BACKGROUND_Z + 1,
                });
            }
            // A failed upload was already reported by `ensure_images`; the
            // opaque desktop colour remains visible underneath.
        }

        let assets = SceneAssets {
            basic: material,
            materials: &self.material_ids,
            material_params: &self.material_params,
            textures: &self.image_ids,
            declared: &self.images,
            warned: &self.warned,
        };

        let surfaces: HashMap<ObjectId, &WindowDraw> = windows
            .iter()
            .map(|window| (window.object, window))
            .collect();

        for id in self.tree.preorder() {
            if id == self.root {
                continue;
            }
            let node = self.tree.object(id)?;
            if !node.visible() {
                continue;
            }
            let Some(style) = self.styles.effective(id) else {
                continue;
            };
            let type_name = self.object_type_name(id);
            let window = surfaces.get(&id).copied();
            let presentation = self.presentation_for(id);
            let canonical = node.rect();
            let visual = presentation.rect.unwrap_or(canonical);
            let origin = Rect::new(
                visual.x + presentation.x,
                visual.y + presentation.y,
                visual.width,
                visual.height,
            );
            let scale_x = if canonical.width > 0.0 {
                unit_scale(visual.width / canonical.width)
            } else {
                1.0
            };
            let scale_y = if canonical.height > 0.0 {
                unit_scale(visual.height / canonical.height)
            } else {
                1.0
            };
            let content = self
                .content_rect(id)
                .map(|rect| {
                    Rect::new(
                        visual.x + (rect.x - canonical.x) * scale_x + presentation.x,
                        visual.y + (rect.y - canonical.y) * scale_y + presentation.y,
                        rect.width * scale_x,
                        rect.height * scale_y,
                    )
                })
                .unwrap_or(origin);
            let drawn = self.behavior.draw(
                &self.tree,
                self.shell.inspector(),
                Some(&self.styles),
                &self.names,
                id,
                desktop.width,
                desktop.height,
            );
            match drawn {
                Some(Ok(commands)) => push_ui_commands(
                    &mut scene,
                    origin,
                    content,
                    node.z(),
                    &commands,
                    &assets,
                    style,
                    window,
                    presentation.opacity,
                    scale_x,
                    scale_y,
                ),
                Some(Err(error)) => {
                    eprintln!("lua draw for #{}: {error}", id.get());
                    push_object(
                        &mut scene,
                        origin,
                        node.z(),
                        &type_name,
                        style,
                        &assets,
                        presentation.opacity,
                    )?;
                    push_surface(&mut scene, content, node.z(), window, presentation.opacity);
                }
                None => {
                    push_object(
                        &mut scene,
                        origin,
                        node.z(),
                        &type_name,
                        style,
                        &assets,
                        presentation.opacity,
                    )?;
                    push_surface(&mut scene, content, node.z(), window, presentation.opacity);
                }
            }
        }

        Ok(scene)
    }
}

fn log_once(warned: &RefCell<HashSet<String>>, key: &str, message: &str) {
    if warned.borrow_mut().insert(key.to_owned()) {
        eprintln!("{message}");
    }
}

pub(super) fn first_panel(
    tree: &ObjectTree,
    shell: &Shell,
) -> Result<Option<ObjectId>, Box<dyn Error>> {
    for id in tree.preorder() {
        let Ok(type_id) = shell.inspector().bound_type(id) else {
            continue;
        };
        if shell.inspector().registry().name(type_id)? == PANEL_TYPE {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn push_surface(scene: &mut Scene, rect: Rect, z: i32, window: Option<&WindowDraw>, opacity: f32) {
    let Some(window) = window else {
        return;
    };
    let base = 10 + z.saturating_mul(4);
    push_window_surface(
        scene,
        rect,
        base + 1,
        window,
        with_opacity(Color::WHITE, opacity),
    );
}

/// Draws a client surface and its subsurface tree.
///
/// The toplevel buffer is drawn with its `xdg_surface` window geometry as the
/// texture source, so a CSD shadow margin is cropped instead of stretched into
/// the window. Child surfaces use the same surface origin and are clipped to the
/// visible window rectangle; the renderer has no scissor state, so clipping is
/// done by shrinking the quad and its source region together.
fn push_window_surface(scene: &mut Scene, visible: Rect, z: i32, window: &WindowDraw, tint: Color) {
    let scale = unit_scale(window.scale);
    let buffer = window.buffer_size.unwrap_or_else(|| {
        (
            (visible.width / scale).round().max(1.0) as u32,
            (visible.height / scale).round().max(1.0) as u32,
        )
    });
    let geometry = visible_geometry(buffer, window.geometry, scale);
    if let Some(texture) = window.texture {
        let source = content_source(buffer, window.geometry, scale);
        push_clipped_texture(scene, visible, visible, source, texture, tint, z);
    }
    for child in &window.children {
        let size = (
            child.buffer_size.0 as f32 / scale,
            child.buffer_size.1 as f32 / scale,
        );
        let dest = child_rect(visible, geometry, child.offset, size);
        let source = Rect::new(
            0.0,
            0.0,
            child.buffer_size.0 as f32,
            child.buffer_size.1 as f32,
        );
        push_clipped_texture(scene, dest, visible, source, child.texture, tint, z);
    }
}

/// Pushes a texture command with `source` cropped to `clip`.
fn push_clipped_texture(
    scene: &mut Scene,
    dest: Rect,
    clip: Rect,
    source: Rect,
    texture: TextureId,
    tint: Color,
    z: i32,
) {
    let Some((rect, source)) = clip_texture(dest, source, clip) else {
        return;
    };
    scene.push(DrawCommand::Texture {
        rect,
        source: Some(source),
        texture,
        tint,
        z,
    });
}

fn has_shader_params(params: &[f32; 8]) -> bool {
    params.iter().any(|value| *value != 0.0)
}

fn unit_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

#[allow(clippy::too_many_arguments)]
fn push_ui_commands(
    scene: &mut Scene,
    origin: Rect,
    surface: Rect,
    z: i32,
    commands: &[UiDrawCommand],
    assets: &SceneAssets<'_>,
    style: &ComputedStyle,
    window: Option<&WindowDraw>,
    presentation_opacity: f32,
    scale_x: f32,
    scale_y: f32,
) {
    let base = 10 + z.saturating_mul(4);
    let shader_scale = assets.shader_scale(style);
    for command in commands {
        match command {
            UiDrawCommand::Rect {
                rect,
                color,
                material,
                params,
                z,
            } => {
                let material_name = material.as_deref();
                let Some(material) =
                    resolve_material(material_name, assets.materials, assets.basic)
                else {
                    continue;
                };
                let Ok(color) =
                    Color::from_hex(color).map(|color| with_opacity(color, presentation_opacity))
                else {
                    eprintln!("lua draw: invalid color '{color}'");
                    continue;
                };
                let params = params.unwrap_or_else(|| assets.shader_params(style, material_name));
                let placed = Rect::new(
                    origin.x + rect.x * scale_x,
                    origin.y + rect.y * scale_y,
                    rect.width * scale_x,
                    rect.height * scale_y,
                );
                let command = if material == assets.basic || !has_shader_params(&params) {
                    quad(placed, color, material, base.saturating_add(*z))
                } else {
                    shader_quad(
                        placed,
                        color,
                        material,
                        params,
                        shader_scale,
                        base.saturating_add(*z),
                    )
                };
                scene.push(command);
            }
            UiDrawCommand::Text {
                origin: text_origin,
                text,
                size,
                color,
                material,
                z,
            } => {
                if material.is_some() {
                    eprintln!("lua draw: custom materials on text are not supported");
                }
                let Ok(color) =
                    Color::from_hex(color).map(|color| with_opacity(color, presentation_opacity))
                else {
                    eprintln!("lua draw: invalid color '{color}'");
                    continue;
                };
                scene.push(DrawCommand::Text {
                    origin: Point::new(
                        origin.x + text_origin.x * scale_x,
                        origin.y + text_origin.y * scale_y,
                    ),
                    text: text.clone(),
                    size: *size * scale_y,
                    color,
                    material: assets.basic,
                    z: base.saturating_add(*z),
                });
            }
            UiDrawCommand::Surface { rect: _, tint, z } => {
                let Some(window) = window else {
                    continue;
                };
                let Ok(tint) =
                    Color::from_hex(tint).map(|color| with_opacity(color, presentation_opacity))
                else {
                    eprintln!("lua draw: invalid surface tint '{tint}'");
                    continue;
                };
                // The engine owns the content area; a Lua draw command cannot
                // paint the client over the titlebar/borders.
                push_window_surface(scene, surface, base.saturating_add(*z), window, tint);
            }
            UiDrawCommand::Image {
                name,
                rect,
                tint,
                z,
            } => {
                // Unknown or failed assets were already logged once by the
                // shared image map; the command is skipped, not the object.
                let Some(texture) = assets.image(name) else {
                    continue;
                };
                let Ok(tint) =
                    Color::from_hex(tint).map(|color| with_opacity(color, presentation_opacity))
                else {
                    eprintln!("lua draw: invalid image tint '{tint}'");
                    continue;
                };
                scene.push(DrawCommand::Texture {
                    source: None,
                    rect: Rect::new(
                        origin.x + rect.x * scale_x,
                        origin.y + rect.y * scale_y,
                        rect.width * scale_x,
                        rect.height * scale_y,
                    ),
                    texture,
                    tint,
                    z: base.saturating_add(*z),
                });
            }
        }
    }
}

fn resolve_material(
    name: Option<&str>,
    material_ids: &HashMap<String, Option<MaterialId>>,
    basic: MaterialId,
) -> Option<MaterialId> {
    match name {
        None => Some(basic),
        Some(name) => match material_ids.get(name) {
            Some(Some(id)) => Some(*id),
            Some(None) => {
                eprintln!("lua draw: material '{name}' failed to register");
                None
            }
            None => {
                eprintln!("lua draw: unknown material '{name}'");
                None
            }
        },
    }
}

fn push_object(
    scene: &mut Scene,
    rect: Rect,
    z: i32,
    type_name: &str,
    style: &ComputedStyle,
    assets: &SceneAssets<'_>,
    presentation_opacity: f32,
) -> Result<(), Box<dyn Error>> {
    if rect.is_empty() || !rect.is_finite() {
        return Ok(());
    }

    let base = 10 + z.saturating_mul(4);
    let material_name = style_text(style, &["material"]);
    let material = assets.material(material_name);
    let shader_params = assets.shader_params(style, material_name);
    let shader_scale = assets.shader_scale(style);
    let opacity = style_opacity(style) * presentation_opacity;

    // A simple hard-edged drop shadow behind the object. It is drawn one z
    // below the background so the opaque fill hides the overlap; there is no
    // blur by design (a blur pass would need a new shader).
    if let Some(shadow) = style_color(style, "shadow")?
        && shadow.a > 0.0
    {
        let (dx, dy) = style_offset(style, "shadow_offset").unwrap_or((0.0, 4.0));
        let shadow_rect = Rect::new(rect.x + dx, rect.y + dy, rect.width, rect.height);
        if !shadow_rect.is_empty() && shadow_rect.is_finite() {
            scene.push(quad(shadow_rect, shadow, material, base.saturating_sub(1)));
        }
    }

    if opacity > 0.0
        && let Some(color) = style_color(style, "background")?
        && color.a > 0.0
    {
        let color = with_opacity(color, opacity);
        scene.push(
            if material == assets.basic || !has_shader_params(&shader_params) {
                quad(rect, color, material, base)
            } else {
                shader_quad(rect, color, material, shader_params, shader_scale, base)
            },
        );
    }

    // `background_gradient` paints over the flat background and below the
    // image/border/text. It is plain indexed geometry with the basic material,
    // so gradient support needs no new shader.
    if opacity > 0.0
        && let Some((from, to)) = style_gradient(assets, style)
    {
        push_vertical_gradient(
            scene,
            rect,
            with_opacity(from, opacity),
            with_opacity(to, opacity),
            assets.basic,
            base,
        );
    }

    // `background_image` draws over the background colour and below the
    // border/text, so an opaque fallback colour still shows through a failed
    // or transparent image.
    if let Some(name) = style_text(style, &["background_image"])
        && let Some(texture) = assets.image(name)
    {
        let placed = background_image_rect(assets, name, rect, style);
        scene.push(DrawCommand::Texture {
            source: None,
            rect: placed,
            texture,
            tint: Color::WHITE,
            z: base,
        });
    }

    // `icon` on buttons and `source` on icons are asset names declared with
    // `wm.image`; the glyph is a 16 px square pinned to the left edge.
    if matches!(type_name, BUTTON_TYPE | ICON_TYPE)
        && let Some(name) = style_text(style, &["icon", "source"])
        && let Some(texture) = assets.image(name)
    {
        let size = style_number(style, "size")
            .filter(|size| size.is_finite() && *size > 0.0)
            .unwrap_or(ICON_SIZE)
            .min(rect.width)
            .min(rect.height);
        let icon = Rect::new(
            rect.x + ICON_PADDING,
            rect.y + (rect.height - size) / 2.0,
            size,
            size,
        );
        scene.push(DrawCommand::Texture {
            source: None,
            rect: icon,
            texture,
            tint: Color::WHITE,
            z: base + 1,
        });
    }

    if opacity > 0.0
        && let Some(width) = style_number(style, "border_width")
        && width > 0.0
        && let Some(color) = style_color(style, "border_color")?
    {
        let color = with_opacity(color, opacity);
        for border in borders(rect, width) {
            scene.push(
                if material == assets.basic || !has_shader_params(&shader_params) {
                    quad(border, color, material, base + 1)
                } else {
                    shader_quad(
                        border,
                        color,
                        material,
                        shader_params,
                        shader_scale,
                        base + 1,
                    )
                },
            );
        }
    }

    if let Some(text) = style_text(style, &["content", "text", "title", "label"]) {
        let size = style_number(style, "size")
            .or_else(|| style_number(style, "font_size"))
            .unwrap_or(14.0);
        let color = style_color(style, "color")?
            .or(style_color(style, "foreground")?)
            .unwrap_or(Color::WHITE);
        scene.push(DrawCommand::Text {
            origin: Point::new(rect.x + 4.0, rect.y + 4.0),
            text: text.to_owned(),
            size,
            color,
            material: assets.basic,
            z: base + 2,
        });
    }

    Ok(())
}

/// Multiplies a colour's alpha by the object's `opacity` style.
fn with_opacity(color: Color, opacity: f32) -> Color {
    Color::new(color.r, color.g, color.b, color.a * opacity)
}

/// Object opacity in `0..=1`; missing or invalid values mean fully opaque.
fn style_opacity(style: &ComputedStyle) -> f32 {
    style
        .get("opacity")
        .and_then(serde_json::Value::as_f64)
        .filter(|value| value.is_finite())
        .map_or(1.0, |value| value.clamp(0.0, 1.0) as f32)
}

/// Reads `shadow_offset` as either `{ x, y }` or `{ x, y }`-style list.
fn style_offset(style: &ComputedStyle, name: &str) -> Option<(f32, f32)> {
    let value = style.get(name)?;
    let pair = match value {
        serde_json::Value::Array(items) => (items.first()?.as_f64()?, items.get(1)?.as_f64()?),
        serde_json::Value::Object(map) => (map.get("x")?.as_f64()?, map.get("y")?.as_f64()?),
        _ => return None,
    };
    (pair.0.is_finite() && pair.1.is_finite()).then_some((pair.0 as f32, pair.1 as f32))
}

/// Parses `background_gradient` as a two-colour vertical ramp.
///
/// Accepted shapes are a list `{ "#top", "#bottom" }` and a map
/// `{ from = ..., to = ... }` (the `start`/`end` aliases are tolerated). A
/// malformed value is reported once and ignored, leaving the flat background.
fn style_gradient(assets: &SceneAssets<'_>, style: &ComputedStyle) -> Option<(Color, Color)> {
    let value = style.get("background_gradient")?;
    if value.is_null()
        || value.as_array().is_some_and(Vec::is_empty)
        || value.as_object().is_some_and(serde_json::Map::is_empty)
    {
        return None;
    }
    let parse =
        |value: &serde_json::Value| value.as_str().and_then(|hex| Color::from_hex(hex).ok());
    let (from, to) = match value {
        serde_json::Value::Array(items) => {
            (items.first().and_then(parse), items.get(1).and_then(parse))
        }
        serde_json::Value::Object(map) => (
            map.get("from").or_else(|| map.get("start")).and_then(parse),
            map.get("to").or_else(|| map.get("end")).and_then(parse),
        ),
        _ => (None, None),
    };
    match (from, to) {
        (Some(from), Some(to)) => Some((from, to)),
        _ => {
            assets.warn_once(
                "gradient:invalid",
                "background_gradient must be two colours; using the flat background",
            );
            None
        }
    }
}

/// Pushes a vertical gradient inside `rect` as four vertices.
///
/// The top edge uses `from`, the bottom edge `to`; no new shader or material is
/// involved, the shared basic material interpolates the vertex colours.
fn push_vertical_gradient(
    scene: &mut Scene,
    rect: Rect,
    from: Color,
    to: Color,
    material: MaterialId,
    z: i32,
) {
    let rgba = |color: Color| [color.r, color.g, color.b, color.a];
    let vertices = vec![
        Vertex {
            position: [rect.x, rect.y],
            uv: [0.0, 0.0],
            color: rgba(from),
        },
        Vertex {
            position: [rect.right(), rect.y],
            uv: [1.0, 0.0],
            color: rgba(from),
        },
        Vertex {
            position: [rect.right(), rect.bottom()],
            uv: [1.0, 1.0],
            color: rgba(to),
        },
        Vertex {
            position: [rect.x, rect.bottom()],
            uv: [0.0, 1.0],
            color: rgba(to),
        },
    ];
    scene.push(DrawCommand::Custom {
        vertices,
        indices: vec![0, 1, 2, 0, 2, 3],
        material,
        z,
    });
}

/// Default size of an `icon`/`source` glyph in logical pixels.
const ICON_SIZE: f32 = 16.0;
/// Inset of an `icon`/`source` glyph from the object's left edge.
const ICON_PADDING: f32 = 4.0;

/// `background_fit` values understood by the generic object renderer.
enum BackgroundFit {
    Stretch,
    Contain,
}

fn background_fit(assets: &SceneAssets<'_>, style: &ComputedStyle) -> BackgroundFit {
    match style_text(style, &["background_fit"]) {
        None | Some("stretch") => BackgroundFit::Stretch,
        Some("contain") => BackgroundFit::Contain,
        Some("tile") => {
            assets.warn_once(
                "fit:tile",
                "background_fit 'tile' is not supported by the clamped texture sampler; using stretch",
            );
            BackgroundFit::Stretch
        }
        Some(other) => {
            assets.warn_once(
                &format!("fit:{other}"),
                &format!("unknown background_fit '{other}'; using stretch"),
            );
            BackgroundFit::Stretch
        }
    }
}

/// Placement of `background_image` inside the object rectangle.
///
/// `stretch` fills the rectangle, `contain` preserves the aspect ratio and
/// centres the image. `tile` is documented as a stretch fallback because the
/// shared sampler clamps to edge and cannot repeat.
fn background_image_rect(
    assets: &SceneAssets<'_>,
    name: &str,
    rect: Rect,
    style: &ComputedStyle,
) -> Rect {
    if matches!(background_fit(assets, style), BackgroundFit::Stretch) {
        return rect;
    }
    let Some((width, height)) = assets.image_size(name) else {
        return rect;
    };
    if width == 0 || height == 0 {
        return rect;
    }
    let scale = (rect.width / width as f32).min(rect.height / height as f32);
    if !scale.is_finite() || scale <= 0.0 {
        return rect;
    }
    Rect::new(
        rect.x + (rect.width - width as f32 * scale) / 2.0,
        rect.y + (rect.height - height as f32 * scale) / 2.0,
        width as f32 * scale,
        height as f32 * scale,
    )
}

fn style_color(style: &ComputedStyle, name: &str) -> Result<Option<Color>, Box<dyn Error>> {
    let Some(value) = style.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let hex = value
        .as_str()
        .ok_or_else(|| format!("{name} must be a color string"))?;
    Ok(Some(Color::from_hex(hex)?))
}

fn style_number(style: &ComputedStyle, name: &str) -> Option<f32> {
    style
        .get(name)
        .and_then(serde_json::Value::as_f64)
        .map(|number| number as f32)
}

fn style_text<'a>(style: &'a ComputedStyle, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| {
        style
            .get(name)
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.is_empty())
    })
}

/// A committed subsurface buffer drawn relative to its parent surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChildDraw {
    pub texture: TextureId,
    pub buffer_size: (u32, u32),
    /// Position relative to the root surface origin, in logical surface units.
    pub offset: (f32, f32),
}

#[derive(Clone, Debug)]
pub struct WindowDraw {
    pub object: ObjectId,
    pub texture: Option<TextureId>,
    pub buffer_size: Option<(u32, u32)>,
    pub geometry: Option<Rect>,
    pub scale: f32,
    pub children: Vec<ChildDraw>,
}

impl WindowDraw {
    #[must_use]
    pub const fn new(object: ObjectId, texture: Option<TextureId>) -> Self {
        Self {
            object,
            texture,
            buffer_size: None,
            geometry: None,
            scale: 1.0,
            children: Vec::new(),
        }
    }
}

pub struct Demo {
    pub workspace: Workspace,
    pub window: ObjectId,
}

impl Demo {
    #[allow(dead_code)] // kept for tests and callers that use the embedded source
    pub fn build(desktop: &DesktopConfig) -> Result<Self, Box<dyn Error>> {
        Self::build_with_source(desktop, DEFAULT_LAYOUT)
    }

    pub fn build_with_source(
        desktop: &DesktopConfig,
        source: &str,
    ) -> Result<Self, Box<dyn Error>> {
        let mut workspace = Workspace::with_layout(desktop, source)?;
        let window = workspace.shell.spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(100.0, 100.0, 800.0, 600.0),
        )?;
        {
            let inspector = workspace.shell.inspector_mut();
            inspector.set(window, "title", json!("Welcome to OuroborosWM"))?;
            inspector.set(window, "background", json!(DEMO_WINDOW_BACKGROUND))?;
            inspector.set(window, "border_width", json!(2.0))?;
        }
        workspace.refresh_styles()?;
        Ok(Self { workspace, window })
    }

    pub fn render(&mut self, desktop: &DesktopConfig) -> Result<RenderedFrame, Box<dyn Error>> {
        let scale = desktop.scale.max(f64::EPSILON) as f32;
        let width = dimension(desktop.width * scale, "config.desktop.width")?;
        let height = dimension(desktop.height * scale, "config.desktop.height")?;
        let context = VulkanContext::new()?;
        let target = OffscreenTarget::new(&context, width, height, DEFAULT_FORMAT)?;
        let mut renderer = SceneRenderer::new(&context, DEFAULT_FORMAT)?;
        self.workspace.ensure_materials(&mut renderer)?;
        self.workspace.ensure_images(&mut renderer)?;
        self.workspace.finish_animations();
        let scene = self
            .workspace
            .scene(
                desktop,
                &[WindowDraw::new(self.window, None)],
                renderer.material(),
            )?
            .scaled(scale);
        let scene = renderer.prepare_scene(&scene)?;
        Ok(renderer.render(&target, &scene, Color::BLACK)?)
    }
}

pub fn quad(rect: Rect, color: Color, material: MaterialId, z: i32) -> DrawCommand {
    DrawCommand::Quad {
        rect,
        color,
        material,
        z,
    }
}

pub fn shader_quad(
    rect: Rect,
    color: Color,
    material: MaterialId,
    params: [f32; 8],
    scale: f32,
    z: i32,
) -> DrawCommand {
    DrawCommand::ShaderQuad {
        rect,
        color,
        material,
        params,
        scale,
        z,
    }
}

#[cfg(test)]
pub(crate) fn window_title_rect(rect: Rect, height: f32) -> Rect {
    Rect::new(rect.x, rect.y, rect.width, height)
}
pub(crate) fn borders(rect: Rect, width: f32) -> [Rect; 4] {
    [
        Rect::new(rect.x, rect.y, rect.width, width),
        Rect::new(rect.x, rect.bottom() - width, rect.width, width),
        Rect::new(rect.x, rect.y, width, rect.height),
        Rect::new(rect.right() - width, rect.y, width, rect.height),
    ]
}
