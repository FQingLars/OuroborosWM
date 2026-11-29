use super::*;

/// Assets resolved once per scene build and shared by every object.
pub(super) struct SceneAssets<'a> {
    /// Built-in material, used when no custom one applies.
    pub basic: MaterialId,
    /// Registered custom materials; `None` marks a material that failed.
    pub materials: &'a HashMap<String, Option<MaterialId>>,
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
            textures: &self.image_ids,
            declared: &self.images,
            warned: &self.warned,
        };

        let textures: HashMap<ObjectId, TextureId> = windows
            .iter()
            .filter_map(|window| window.texture.map(|texture| (window.object, texture)))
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
            let texture = textures.get(&id).copied();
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
                    node.rect(),
                    node.z(),
                    &commands,
                    &self.material_ids,
                    material,
                    texture,
                ),
                Some(Err(error)) => {
                    eprintln!("lua draw for #{}: {error}", id.get());
                    push_object(
                        &mut scene,
                        node.rect(),
                        node.z(),
                        &type_name,
                        style,
                        &assets,
                    )?;
                    push_surface(&mut scene, node.rect(), node.z(), texture);
                }
                None => {
                    push_object(
                        &mut scene,
                        node.rect(),
                        node.z(),
                        &type_name,
                        style,
                        &assets,
                    )?;
                    push_surface(&mut scene, node.rect(), node.z(), texture);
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

fn push_surface(scene: &mut Scene, rect: Rect, z: i32, texture: Option<TextureId>) {
    let Some(texture) = texture else {
        return;
    };
    let base = 10 + z.saturating_mul(4);
    scene.push(DrawCommand::Texture {
        rect,
        texture,
        tint: Color::WHITE,
        z: base + 1,
    });
}

fn push_ui_commands(
    scene: &mut Scene,
    origin: Rect,
    z: i32,
    commands: &[UiDrawCommand],
    material_ids: &HashMap<String, Option<MaterialId>>,
    basic: MaterialId,
    texture: Option<TextureId>,
) {
    let base = 10 + z.saturating_mul(4);
    for command in commands {
        match command {
            UiDrawCommand::Rect {
                rect,
                color,
                material,
                z,
            } => {
                let Some(material) = resolve_material(material.as_deref(), material_ids, basic)
                else {
                    continue;
                };
                let Ok(color) = Color::from_hex(color) else {
                    eprintln!("lua draw: invalid color '{color}'");
                    continue;
                };
                scene.push(quad(
                    Rect::new(
                        origin.x + rect.x,
                        origin.y + rect.y,
                        rect.width,
                        rect.height,
                    ),
                    color,
                    material,
                    base.saturating_add(*z),
                ));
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
                let Ok(color) = Color::from_hex(color) else {
                    eprintln!("lua draw: invalid color '{color}'");
                    continue;
                };
                scene.push(DrawCommand::Text {
                    origin: Point::new(origin.x + text_origin.x, origin.y + text_origin.y),
                    text: text.clone(),
                    size: *size,
                    color,
                    material: basic,
                    z: base.saturating_add(*z),
                });
            }
            UiDrawCommand::Surface { rect, tint, z } => {
                let Some(texture) = texture else {
                    continue;
                };
                let Ok(tint) = Color::from_hex(tint) else {
                    eprintln!("lua draw: invalid surface tint '{tint}'");
                    continue;
                };
                scene.push(DrawCommand::Texture {
                    rect: Rect::new(
                        origin.x + rect.x,
                        origin.y + rect.y,
                        rect.width,
                        rect.height,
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
) -> Result<(), Box<dyn Error>> {
    if rect.is_empty() || !rect.is_finite() {
        return Ok(());
    }

    let base = 10 + z.saturating_mul(4);
    let material = assets.material(style_text(style, &["material"]));

    if let Some(color) = style_color(style, "background")?
        && color.a > 0.0
    {
        scene.push(quad(rect, color, material, base));
    }

    // `background_image` draws over the background colour and below the
    // border/text, so an opaque fallback colour still shows through a failed
    // or transparent image.
    if let Some(name) = style_text(style, &["background_image"])
        && let Some(texture) = assets.image(name)
    {
        let placed = background_image_rect(assets, name, rect, style);
        scene.push(DrawCommand::Texture {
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
            rect: icon,
            texture,
            tint: Color::WHITE,
            z: base + 1,
        });
    }

    if let Some(width) = style_number(style, "border_width")
        && width > 0.0
        && let Some(color) = style_color(style, "border_color")?
    {
        for border in borders(rect, width) {
            scene.push(quad(border, color, material, base + 1));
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

#[derive(Clone, Copy, Debug)]
pub struct WindowDraw {
    pub object: ObjectId,
    pub texture: Option<TextureId>,
}

impl WindowDraw {
    #[must_use]
    pub const fn new(object: ObjectId, texture: Option<TextureId>) -> Self {
        Self { object, texture }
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
        let scene = self
            .workspace
            .scene(
                desktop,
                &[WindowDraw::new(self.window, None)],
                renderer.material(),
            )?
            .scaled(scale);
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
