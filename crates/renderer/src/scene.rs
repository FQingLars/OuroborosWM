//! Scene renderer: turns the renderer-independent [`Scene`] into Vulkan draws.
//!
//! Solid quads with either the built-in or a registered custom material,
//! textured quads and atlas-backed text share one frame. Arbitrary indexed
//! geometry still needs a dedicated renderer and is rejected instead of being
//! silently skipped.

use std::collections::HashMap;

use ash::vk;
use ouroboroswm_core::Rect;

use crate::offscreen::DrawBatch;
use crate::text::{PlacedGlyph, TextRenderer};
use crate::{
    Color, DrawCommand, GraphicsPipeline, MaterialId, MaterialRegistry, OffscreenTarget,
    RenderedFrame, Scene, SpirvModule, TextureRenderer, Vertex, VulkanContext, VulkanError,
};

const BASIC_VERTEX_SPV: &[u8] = include_bytes!("../tests/shaders/basic.vert.spv");
const BASIC_FRAGMENT_SPV: &[u8] = include_bytes!("../tests/shaders/basic.frag.spv");

/// Renders solid, textured, text and custom-material scene commands into an
/// offscreen target.
pub struct SceneRenderer<'a> {
    solid: GraphicsPipeline<'a>,
    textures: TextureRenderer<'a>,
    text: TextRenderer<'a>,
    materials: MaterialRegistry,
    custom: HashMap<MaterialId, GraphicsPipeline<'a>>,
}

impl std::fmt::Debug for SceneRenderer<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SceneRenderer")
            .field("format", &self.solid.format())
            .finish()
    }
}

impl<'a> SceneRenderer<'a> {
    pub fn new(context: &'a VulkanContext, format: vk::Format) -> Result<Self, VulkanError> {
        let vertex = SpirvModule::from_bytes(BASIC_VERTEX_SPV)?;
        let fragment = SpirvModule::from_bytes(BASIC_FRAGMENT_SPV)?;
        let mut materials = MaterialRegistry::new();
        let basic = materials.register_stages(vertex, fragment, "main", "main")?;
        debug_assert_eq!(basic, MaterialId::from_raw(0));
        let material = materials.get(basic)?;
        Ok(Self {
            solid: context.create_pipeline(material, format)?,
            textures: TextureRenderer::new(context, format)?,
            text: TextRenderer::new(context, format)?,
            materials,
            custom: HashMap::new(),
        })
    }

    /// Registers a custom SPIR-V material and builds its pipeline for the
    /// renderer's target format.
    ///
    /// Both modules must carry the shared [`Vertex`] contract at entry points
    /// named by `vertex_entry` and `fragment_entry`. The returned id can be used
    /// in [`DrawCommand::Quad`]; an unknown id fails the frame with
    /// [`VulkanError::UnknownMaterial`]. If pipeline creation fails, the
    /// material is not left registered.
    pub fn register_material(
        &mut self,
        vertex_spv: &[u8],
        fragment_spv: &[u8],
        vertex_entry: &str,
        fragment_entry: &str,
    ) -> Result<MaterialId, VulkanError> {
        let vertex = SpirvModule::from_bytes(vertex_spv)?;
        let fragment = SpirvModule::from_bytes(fragment_spv)?;
        let id = self
            .materials
            .register_stages(vertex, fragment, vertex_entry, fragment_entry)?;
        let pipeline = {
            let material = self.materials.get(id)?;
            self.solid
                .context()
                .create_pipeline(material, self.format())
        };
        match pipeline {
            Ok(pipeline) => {
                self.custom.insert(id, pipeline);
                Ok(id)
            }
            Err(error) => {
                // Keep the registry free of materials that cannot be drawn.
                let _ = self.materials.remove(id);
                Err(error)
            }
        }
    }

    #[must_use]
    pub const fn material(&self) -> MaterialId {
        MaterialId::from_raw(0)
    }

    #[must_use]
    pub const fn format(&self) -> vk::Format {
        self.solid.format()
    }

    /// Mutable access to uploaded textures used by [`DrawCommand::Texture`].
    pub const fn textures_mut(&mut self) -> &mut TextureRenderer<'a> {
        &mut self.textures
    }

    #[must_use]
    pub const fn textures(&self) -> &TextureRenderer<'a> {
        &self.textures
    }

    /// Renders `scene` in stable z-order. Empty or non-finite quads are
    /// skipped; unsupported commands fail the whole frame.
    pub fn render(
        &self,
        target: &OffscreenTarget<'_>,
        scene: &Scene,
        clear: Color,
    ) -> Result<RenderedFrame, VulkanError> {
        if target.format() != self.solid.format() {
            return Err(VulkanError::FormatMismatch {
                pipeline: self.solid.format(),
                target: target.format(),
            });
        }
        let batches = self.batches(scene, target.width(), target.height())?;
        target.render_batches(clear, &batches)
    }

    /// Translates a scene into draw batches for a target of `width` x `height`.
    /// Used by both the offscreen target and the window swapchain.
    pub(crate) fn batches(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
    ) -> Result<Vec<DrawBatch<'a>>, VulkanError> {
        let commands = scene.sorted();

        // First pass: rasterize and cache missing glyphs. The atlas is uploaded
        // once below, so no batch can reference a texture that is replaced
        // while this frame is still being built.
        let mut layouts: Vec<Option<Vec<PlacedGlyph>>> = Vec::with_capacity(commands.len());
        for command in &commands {
            match command {
                DrawCommand::Text {
                    origin,
                    text,
                    size,
                    material,
                    ..
                } => {
                    if *material != self.material() {
                        return Err(VulkanError::UnsupportedDrawCommand(
                            "text with a non-basic material",
                        ));
                    }
                    layouts.push(Some(self.text.layout(*origin, text, *size)?));
                }
                _ => layouts.push(None),
            }
        }
        self.text.sync()?;
        let text_descriptor = self.text.descriptor_set()?;
        let text_pipeline = self.text.pipeline();

        let mut batches: Vec<DrawBatch<'a>> = Vec::new();
        for (index, command) in commands.into_iter().enumerate() {
            match command {
                DrawCommand::Quad {
                    rect,
                    color,
                    material,
                    ..
                } => {
                    let pipeline = if material == self.material() {
                        self.solid.binding()
                    } else {
                        match self.custom.get(&material) {
                            Some(pipeline) => pipeline.binding(),
                            None => return Err(VulkanError::UnknownMaterial(material)),
                        }
                    };
                    let mut vertices = Vec::new();
                    push_quad(&mut vertices, rect, color, width, height);
                    if vertices.is_empty() {
                        continue;
                    }
                    match batches.last_mut() {
                        Some(batch)
                            if batch.descriptor_set.is_none()
                                && batch.pipeline.pipeline == pipeline.pipeline =>
                        {
                            batch.vertices.extend(vertices);
                        }
                        _ => batches.push(DrawBatch {
                            pipeline,
                            descriptor_set: None,
                            vertices,
                        }),
                    }
                }
                DrawCommand::Texture {
                    rect,
                    texture,
                    tint,
                    ..
                } => {
                    let descriptor_set = self.textures.descriptor_set(texture)?;
                    let mut vertices = Vec::new();
                    push_quad(&mut vertices, rect, tint, width, height);
                    if vertices.is_empty() {
                        continue;
                    }
                    match batches.last_mut() {
                        Some(batch) if batch.descriptor_set == Some(descriptor_set) => {
                            batch.vertices.extend(vertices);
                        }
                        _ => batches.push(DrawBatch {
                            pipeline: self.textures.pipeline().binding(),
                            descriptor_set: Some(descriptor_set),
                            vertices,
                        }),
                    }
                }
                DrawCommand::Text { color, .. } => {
                    let Some(glyphs) = layouts[index].take() else {
                        continue;
                    };
                    let Some(descriptor_set) = text_descriptor else {
                        continue;
                    };
                    let mut vertices = Vec::new();
                    for glyph in glyphs {
                        push_textured_quad(
                            &mut vertices,
                            glyph.rect,
                            glyph.uv,
                            color,
                            width,
                            height,
                        );
                    }
                    if vertices.is_empty() {
                        continue;
                    }
                    match batches.last_mut() {
                        Some(batch) if batch.descriptor_set == Some(descriptor_set) => {
                            batch.vertices.extend(vertices);
                        }
                        _ => batches.push(DrawBatch {
                            pipeline: text_pipeline,
                            descriptor_set: Some(descriptor_set),
                            vertices,
                        }),
                    }
                }
                DrawCommand::Custom { .. } => {
                    return Err(VulkanError::UnsupportedDrawCommand("custom geometry"));
                }
            }
        }
        Ok(batches)
    }
}

fn push_quad(vertices: &mut Vec<Vertex>, rect: Rect, color: Color, width: u32, height: u32) {
    push_textured_quad(vertices, rect, [0.0, 0.0, 1.0, 1.0], color, width, height);
}

fn push_textured_quad(
    vertices: &mut Vec<Vertex>,
    rect: Rect,
    uv: [f32; 4],
    color: Color,
    width: u32,
    height: u32,
) {
    if rect.is_empty() || !rect.is_finite() || !uv.iter().all(|value| value.is_finite()) {
        return;
    }
    let width = width as f32;
    let height = height as f32;
    let left = 2.0 * rect.x / width - 1.0;
    let right = 2.0 * (rect.x + rect.width) / width - 1.0;
    let top = 2.0 * rect.y / height - 1.0;
    let bottom = 2.0 * (rect.y + rect.height) / height - 1.0;
    if !left.is_finite() || !right.is_finite() || !top.is_finite() || !bottom.is_finite() {
        return;
    }

    let [u0, v0, u1, v1] = uv;
    let color = [color.r, color.g, color.b, color.a];
    let corners = [
        ([left, top], [u0, v0]),
        ([right, top], [u1, v0]),
        ([right, bottom], [u1, v1]),
        ([left, top], [u0, v0]),
        ([right, bottom], [u1, v1]),
        ([left, bottom], [u0, v1]),
    ];
    vertices.extend(corners.into_iter().map(|(position, uv)| Vertex {
        position,
        uv,
        color,
    }));
}

#[cfg(test)]
mod tests {
    use super::SceneRenderer;
    use crate::{
        Color, DrawCommand, MaterialId, OffscreenTarget, Scene, TextureId, VulkanContext,
        VulkanError,
    };
    use ash::vk;
    use ouroboroswm_core::{Point, Rect};

    const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

    const CUSTOM_VERTEX_SPV: &[u8] = include_bytes!("../tests/shaders/custom.vert.spv");
    const CUSTOM_FRAGMENT_SPV: &[u8] = include_bytes!("../tests/shaders/custom.frag.spv");

    fn context() -> Option<VulkanContext> {
        match VulkanContext::new() {
            Ok(context) => Some(context),
            Err(error) => {
                eprintln!("skipping scene Vulkan test: {error}");
                None
            }
        }
    }

    fn quad(rect: Rect, color: Color, z: i32) -> DrawCommand {
        DrawCommand::Quad {
            rect,
            color,
            material: MaterialId::from_raw(0),
            z,
        }
    }

    fn assert_rgba(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!(
                actual.abs_diff(expected) <= tolerance,
                "expected {expected}, got {actual} (tolerance {tolerance})"
            );
        }
    }

    fn checker_texture(renderer: &mut SceneRenderer<'_>) -> TextureId {
        // 2x2 RGBA: red, green / blue, white.
        let pixels = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        renderer
            .textures_mut()
            .upload(2, 2, vk::Format::R8G8B8A8_UNORM, &pixels)
            .unwrap()
    }

    #[test]
    fn renders_a_solid_quad_in_device_pixels() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 64, 64, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 32.0, 32.0),
            Color::from_rgba8(255, 0, 0, 255),
            0,
        ));
        let frame = renderer
            .render(&target, &scene, Color::from_rgba8(0, 0, 0, 255))
            .unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(40, 40).unwrap(), [0, 0, 0, 255], 1);
    }

    #[test]
    fn renders_every_pixel_of_a_fullscreen_quad() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 4, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 8.0, 4.0),
            Color::from_rgba8(10, 20, 30, 255),
            0,
        ));
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        for y in 0..4 {
            for x in 0..8 {
                assert_rgba(frame.pixel_rgba(x, y).unwrap(), [10, 20, 30, 255], 1);
            }
        }
    }

    #[test]
    fn later_z_wins_and_equal_z_keeps_insertion_order() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 16, 16, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 16.0, 16.0),
            Color::from_rgba8(255, 0, 0, 255),
            0,
        ));
        scene.push(quad(
            Rect::new(4.0, 4.0, 8.0, 8.0),
            Color::from_rgba8(0, 0, 255, 255),
            1,
        ));
        scene.push(quad(
            Rect::new(4.0, 4.0, 8.0, 8.0),
            Color::from_rgba8(0, 255, 0, 255),
            1,
        ));
        let frame = renderer
            .render(&target, &scene, Color::from_rgba8(0, 0, 0, 255))
            .unwrap();
        assert_rgba(frame.pixel_rgba(6, 6).unwrap(), [0, 255, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(1, 1).unwrap(), [255, 0, 0, 255], 1);
    }

    #[test]
    fn maps_top_left_rect_origin_to_the_top_of_the_frame() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 8.0, 4.0),
            Color::from_rgba8(255, 0, 0, 255),
            0,
        ));
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(4, 1).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(4, 7).unwrap(), [0, 0, 0, 255], 1);
    }

    #[test]
    fn empty_scene_is_a_clear_only_frame() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let frame = renderer
            .render(&target, &Scene::new(), Color::from_rgba8(1, 2, 3, 255))
            .unwrap();
        assert_rgba(frame.pixel_rgba(4, 4).unwrap(), [1, 2, 3, 255], 1);
    }

    #[test]
    fn alpha_blends_quads_in_z_order() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 8.0, 8.0),
            Color::from_rgba8(255, 0, 0, 255),
            0,
        ));
        scene.push(quad(
            Rect::new(0.0, 0.0, 8.0, 8.0),
            Color::from_rgba8(0, 0, 255, 128),
            1,
        ));
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(4, 4).unwrap(), [127, 0, 128, 128], 2);
    }

    #[test]
    fn skips_empty_and_non_finite_rects() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 0.0, 8.0),
            Color::from_rgba8(255, 0, 0, 255),
            0,
        ));
        scene.push(quad(
            Rect::new(f32::NAN, 0.0, 8.0, 8.0),
            Color::from_rgba8(0, 255, 0, 255),
            1,
        ));
        scene.push(quad(
            Rect::new(f32::MAX, 0.0, f32::MAX, 8.0),
            Color::from_rgba8(0, 0, 255, 255),
            2,
        ));
        let frame = renderer
            .render(&target, &scene, Color::from_rgba8(1, 1, 1, 255))
            .unwrap();
        assert_rgba(frame.pixel_rgba(4, 4).unwrap(), [1, 1, 1, 255], 1);
    }

    #[test]
    fn rejects_custom_commands() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut custom_scene = Scene::new();
        custom_scene.push(DrawCommand::Custom {
            vertices: Vec::new(),
            indices: Vec::new(),
            material: MaterialId::from_raw(0),
            z: 0,
        });
        assert!(matches!(
            renderer.render(&target, &custom_scene, Color::BLACK),
            Err(VulkanError::UnsupportedDrawCommand("custom geometry"))
        ));
    }

    #[test]
    fn renders_text_with_non_background_pixels() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 160, 64, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::Text {
            origin: Point::new(8.0, 8.0),
            text: "Hello".into(),
            size: 32.0,
            color: Color::WHITE,
            material: MaterialId::from_raw(0),
            z: 0,
        });
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();

        let mut lit = 0;
        for y in 0..64 {
            for x in 0..160 {
                if frame.pixel_rgba(x, y).unwrap()[0] > 32 {
                    lit += 1;
                }
            }
        }
        assert!(lit > 100, "expected visible text pixels, got {lit}");

        // The glyphs sit in the upper band; nothing should paint below them.
        let mut bottom_lit = 0;
        for y in 48..64 {
            for x in 0..160 {
                if frame.pixel_rgba(x, y).unwrap()[0] > 32 {
                    bottom_lit += 1;
                }
            }
        }
        assert_eq!(bottom_lit, 0, "text leaked below its line box");
    }

    #[test]
    fn text_blends_over_background_and_keeps_z_order() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 96, 48, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 96.0, 48.0),
            Color::from_rgba8(255, 0, 0, 255),
            0,
        ));
        scene.push(DrawCommand::Text {
            origin: Point::new(4.0, 4.0),
            text: "Z".into(),
            size: 28.0,
            color: Color::from_rgba8(0, 0, 255, 255),
            material: MaterialId::from_raw(0),
            z: 1,
        });
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(1, 1).unwrap(), [255, 0, 0, 255], 1);

        let mut blue_is_visible = false;
        for y in 0..48 {
            for x in 0..96 {
                let [red, _, blue, _] = frame.pixel_rgba(x, y).unwrap();
                if blue > 64 && red < 200 {
                    blue_is_visible = true;
                }
            }
        }
        assert!(blue_is_visible, "expected blue glyph pixels over red");
    }

    #[test]
    fn uploads_new_glyphs_between_frames_and_reuses_cached_ones() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 96, 48, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();

        let lit_pixels = |text: &str| {
            let mut scene = Scene::new();
            scene.push(DrawCommand::Text {
                origin: Point::new(4.0, 4.0),
                text: text.into(),
                size: 28.0,
                color: Color::WHITE,
                material: MaterialId::from_raw(0),
                z: 0,
            });
            let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
            (0..48)
                .flat_map(|y| (0..96).map(move |x| (x, y)))
                .filter(|&(x, y)| frame.pixel_rgba(x, y).unwrap()[0] > 32)
                .count()
        };

        assert!(lit_pixels("A") > 20);
        // A new glyph replaces the atlas texture; the old descriptor set must
        // not be referenced after it is released.
        assert!(lit_pixels("B") > 20);
        // The cached path must still render correctly.
        assert!(lit_pixels("A") > 20);
    }

    #[test]
    fn text_with_whitespace_is_a_clear_only_frame() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 32, 32, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::Text {
            origin: Point::new(0.0, 0.0),
            text: "   ".into(),
            size: 16.0,
            color: Color::WHITE,
            material: MaterialId::from_raw(0),
            z: 0,
        });
        let frame = renderer
            .render(&target, &scene, Color::from_rgba8(4, 5, 6, 255))
            .unwrap();
        assert_rgba(frame.pixel_rgba(16, 16).unwrap(), [4, 5, 6, 255], 1);
    }

    #[test]
    fn rejects_unknown_material() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::Quad {
            rect: Rect::new(0.0, 0.0, 8.0, 8.0),
            color: Color::WHITE,
            material: MaterialId::from_raw(99),
            z: 0,
        });
        assert!(matches!(
            renderer.render(&target, &scene, Color::BLACK),
            Err(VulkanError::UnknownMaterial(id)) if id == MaterialId::from_raw(99)
        ));
    }

    #[test]
    fn custom_material_swaps_color_and_composes_with_basic_quads() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 16, 16, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let custom = renderer
            .register_material(CUSTOM_VERTEX_SPV, CUSTOM_FRAGMENT_SPV, "main", "main")
            .unwrap();
        assert_ne!(custom, renderer.material());

        // Custom below, basic above: the basic quad wins where they overlap.
        let mut scene = Scene::new();
        scene.push(DrawCommand::Quad {
            rect: Rect::new(0.0, 0.0, 16.0, 16.0),
            color: Color::from_rgba8(10, 20, 30, 255),
            material: custom,
            z: 0,
        });
        scene.push(quad(
            Rect::new(0.0, 0.0, 8.0, 8.0),
            Color::from_rgba8(200, 100, 50, 255),
            1,
        ));
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [200, 100, 50, 255], 1);
        // The custom fragment shader rotates RGB: (10, 20, 30) -> (30, 10, 20).
        assert_rgba(frame.pixel_rgba(12, 12).unwrap(), [30, 10, 20, 255], 1);

        // Basic below, custom above: the same pipelines compose the other way.
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 16.0, 16.0),
            Color::from_rgba8(200, 100, 50, 255),
            0,
        ));
        scene.push(DrawCommand::Quad {
            rect: Rect::new(0.0, 0.0, 8.0, 8.0),
            color: Color::from_rgba8(10, 20, 30, 255),
            material: custom,
            z: 1,
        });
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [30, 10, 20, 255], 1);
        assert_rgba(frame.pixel_rgba(12, 12).unwrap(), [200, 100, 50, 255], 1);
    }

    #[test]
    fn duplicate_custom_materials_render_across_frames() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 16, 16, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let first = renderer
            .register_material(CUSTOM_VERTEX_SPV, CUSTOM_FRAGMENT_SPV, "main", "main")
            .unwrap();
        let second = renderer
            .register_material(CUSTOM_VERTEX_SPV, CUSTOM_FRAGMENT_SPV, "main", "main")
            .unwrap();
        assert_ne!(first, second, "each registration must get a fresh id");
        assert_ne!(first, renderer.material());
        assert_ne!(second, renderer.material());

        let mut scene = Scene::new();
        scene.push(DrawCommand::Quad {
            rect: Rect::new(0.0, 0.0, 16.0, 16.0),
            color: Color::from_rgba8(10, 20, 30, 255),
            material: first,
            z: 0,
        });
        scene.push(DrawCommand::Quad {
            rect: Rect::new(0.0, 0.0, 8.0, 8.0),
            color: Color::from_rgba8(40, 50, 60, 255),
            material: second,
            z: 1,
        });

        for _ in 0..2 {
            let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
            assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [60, 40, 50, 255], 1);
            assert_rgba(frame.pixel_rgba(12, 12).unwrap(), [30, 10, 20, 255], 1);
        }
    }

    #[test]
    fn rejects_a_target_with_a_different_format() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, vk::Format::R8G8B8A8_UNORM).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        assert!(matches!(
            renderer.render(&target, &Scene::new(), Color::BLACK),
            Err(VulkanError::FormatMismatch { .. })
        ));
    }

    #[test]
    fn textures_keep_top_left_orientation() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let texture = checker_texture(&mut renderer);
        let mut scene = Scene::new();
        scene.push(DrawCommand::Texture {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            texture,
            tint: Color::WHITE,
            z: 0,
        });
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(1, 1).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(2, 1).unwrap(), [0, 255, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(1, 2).unwrap(), [0, 0, 255, 255], 1);
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [255, 255, 255, 255], 1);
    }

    #[test]
    fn solid_and_textured_batches_compose_in_z_order() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let texture = checker_texture(&mut renderer);

        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, 8.0, 8.0),
            Color::from_rgba8(10, 20, 30, 255),
            0,
        ));
        scene.push(DrawCommand::Texture {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            texture,
            tint: Color::WHITE,
            z: 1,
        });
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(1, 1).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(7, 7).unwrap(), [10, 20, 30, 255], 1);

        let mut scene = Scene::new();
        scene.push(DrawCommand::Texture {
            rect: Rect::new(0.0, 0.0, 8.0, 8.0),
            texture,
            tint: Color::WHITE,
            z: 0,
        });
        scene.push(quad(
            Rect::new(0.0, 0.0, 8.0, 8.0),
            Color::from_rgba8(10, 20, 30, 255),
            1,
        ));
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(1, 1).unwrap(), [10, 20, 30, 255], 1);
    }

    #[test]
    fn tint_multiplies_texture_pixels() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let texture = checker_texture(&mut renderer);
        let mut scene = Scene::new();
        scene.push(DrawCommand::Texture {
            rect: Rect::new(0.0, 0.0, 8.0, 8.0),
            texture,
            tint: Color::from_rgba8(128, 128, 128, 255),
            z: 0,
        });
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(1, 1).unwrap(), [128, 0, 0, 255], 2);
    }

    #[test]
    fn missing_texture_fails_the_frame() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::Texture {
            rect: Rect::new(0.0, 0.0, 8.0, 8.0),
            texture: TextureId::from_raw(999),
            tint: Color::WHITE,
            z: 0,
        });
        assert!(matches!(
            renderer.render(&target, &scene, Color::BLACK),
            Err(VulkanError::TextureNotFound(id)) if id == TextureId::from_raw(999)
        ));
    }
}
