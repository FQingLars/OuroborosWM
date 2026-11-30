//! Scene renderer: turns the renderer-independent [`Scene`] into Vulkan draws.
//!
//! Solid quads with either the built-in or a registered custom material,
//! arbitrary indexed `Custom` geometry, textured quads and atlas-backed text
//! share one frame and one pipeline path. Batching only merges consecutive
//! commands with identical pipeline/descriptor state; custom indexed geometry is
//! promoted into the same vertex/index stream as quads.

use std::cell::Cell;
use std::collections::HashMap;

use ash::vk;
use ouroboroswm_core::Rect;

use crate::offscreen::DrawBatch;
use crate::text::{PlacedGlyph, TextRenderer};
use crate::texture::{RenderTarget, TextureId};
use crate::vulkan::PipelineBinding;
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
    custom: HashMap<MaterialId, CustomMaterial<'a>>,
    /// Low-resolution material targets keyed by the full command identity.
    low_res: HashMap<LowResKey, TextureId>,
    /// Seconds since the compositor started, forwarded to every batch as the
    /// first push-constant float. `Cell` keeps `batches(&self)` cheap while
    /// letting the presenter advance animations every frame.
    frame_time: Cell<f32>,
}

/// Pipelines for one registered material. `text` carries the glyph-atlas
/// descriptor set layout so `DrawCommand::Text` can bind the atlas at set 0,
/// binding 0; `solid` has no descriptor sets for Quad/Custom geometry.
struct CustomMaterial<'a> {
    solid: GraphicsPipeline<'a>,
    text: GraphicsPipeline<'a>,
}

/// Identity of a downscaled material target. Rect coordinates are hashed as
/// bits so two equal-sized quads at different positions never share a target.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LowResKey {
    material: MaterialId,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    z: i32,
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
            low_res: HashMap::new(),
            frame_time: Cell::new(0.0),
        })
    }

    /// Sets the frame clock used by animated custom materials. The value is
    /// forwarded as the first push-constant float of every draw batch.
    pub fn set_frame_time(&self, seconds: f32) {
        self.frame_time
            .set(if seconds.is_finite() && seconds >= 0.0 {
                seconds
            } else {
                0.0
            });
    }

    #[must_use]
    pub fn frame_time(&self) -> f32 {
        self.frame_time.get()
    }

    /// Registers a custom SPIR-V material and builds its pipelines for the
    /// renderer's target format.
    ///
    /// Both modules must carry the shared [`Vertex`] contract at entry points
    /// named by `vertex_entry` and `fragment_entry`. The returned id can be used
    /// in [`DrawCommand::Quad`], [`DrawCommand::Custom`] and
    /// [`DrawCommand::Text`]; an unknown id fails the frame with
    /// [`VulkanError::UnknownMaterial`]. Text pipelines expose the glyph atlas
    /// as a combined image sampler at set 0, binding 0, so a custom fragment
    /// shader can sample glyph coverage; shaders that ignore it still render
    /// (the glyph quads are then painted with the shader's own color). If
    /// pipeline creation fails, the material is not left registered.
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
        let set_layout = self.textures.descriptor_set_layout();
        let pipelines = {
            let material = self.materials.get(id)?;
            let context = self.solid.context();
            let format = self.format();
            context.create_pipeline(material, format).and_then(|solid| {
                context
                    .create_pipeline_with_descriptor_layouts(material, format, &[set_layout])
                    .map(|text| CustomMaterial { solid, text })
            })
        };
        match pipelines {
            Ok(pipelines) => {
                self.custom.insert(id, pipelines);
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

    /// Replaces downscaled [`DrawCommand::ShaderQuad`]s with textured quads
    /// rendered into persistent low-resolution targets.
    ///
    /// Full-resolution command lists pass through unchanged. Targets are keyed
    /// by material and command identity, so repeated frames reuse the same
    /// image while a moved or resized object gets a fresh one.
    pub fn prepare_scene(&mut self, scene: &Scene) -> Result<Scene, VulkanError> {
        let mut prepared = Scene::new();
        let mut used = Vec::new();
        for command in scene.commands() {
            let DrawCommand::ShaderQuad {
                rect,
                color,
                material,
                params,
                scale,
                z,
            } = command
            else {
                prepared.push(command.clone());
                continue;
            };
            if !scale.is_finite() || *scale >= 0.999 || !rect.is_finite() || rect.is_empty() {
                prepared.push(command.clone());
                continue;
            }
            let width = (rect.width * scale.clamp(0.25, 1.0))
                .ceil()
                .clamp(1.0, 8192.0);
            let height = (rect.height * scale.clamp(0.25, 1.0))
                .ceil()
                .clamp(1.0, 8192.0);
            let (width, height) = (width as u32, height as u32);
            let key = LowResKey {
                material: *material,
                x: rect.x.to_bits(),
                y: rect.y.to_bits(),
                width,
                height,
                z: *z,
            };
            let texture = match self
                .low_res
                .get(&key)
                .copied()
                .filter(|id| self.textures.texture_size(*id) == Some((width, height)))
            {
                Some(texture) => texture,
                None => {
                    let texture =
                        self.textures
                            .create_render_target(width, height, self.format())?;
                    if let Some(old) = self.low_res.insert(key, texture) {
                        self.textures.remove(old);
                    }
                    texture
                }
            };
            used.push(texture);
            let target = self
                .textures
                .render_target(texture)
                .ok_or(VulkanError::TextureNotFound(texture))?;
            let mut temp = Scene::new();
            temp.push(DrawCommand::ShaderQuad {
                rect: Rect::new(0.0, 0.0, width as f32, height as f32),
                color: *color,
                material: *material,
                params: *params,
                scale: 1.0,
                z: 0,
            });
            let batches = self.batches(&temp, width, height)?;
            self.render_to_texture(&target, &batches)?;
            prepared.push(DrawCommand::Texture {
                rect: *rect,
                source: None,
                texture,
                tint: Color::WHITE,
                z: *z,
            });
        }

        let stale: Vec<(LowResKey, TextureId)> = self
            .low_res
            .iter()
            .filter(|(_, texture)| !used.contains(texture))
            .map(|(key, texture)| (*key, *texture))
            .collect();
        for (key, texture) in stale {
            self.low_res.remove(&key);
            self.textures.remove(texture);
        }
        Ok(prepared)
    }

    /// Renders one prepared batch list into a texture and leaves it in
    /// `SHADER_READ_ONLY_OPTIMAL` for the following composite pass.
    fn render_to_texture(
        &self,
        target: &RenderTarget,
        batches: &[DrawBatch<'_>],
    ) -> Result<(), VulkanError> {
        crate::offscreen::render_batches_to_image(
            self.solid.context(),
            target.image,
            target.view,
            vk::Extent2D {
                width: target.width,
                height: target.height,
            },
            batches,
        )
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
        // while this frame is still being built. Custom text materials are
        // checked here so an unknown id fails the frame before any GPU work.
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
                    if *material != self.material() && !self.custom.contains_key(material) {
                        return Err(VulkanError::UnknownMaterial(*material));
                    }
                    layouts.push(Some(self.text.layout(*origin, text, *size)?));
                }
                _ => layouts.push(None),
            }
        }
        self.text.sync()?;
        let text_descriptor = self.text.descriptor_set()?;

        let mut batches: Vec<DrawBatch<'a>> = Vec::new();
        for (index, command) in commands.into_iter().enumerate() {
            match command {
                DrawCommand::Quad {
                    rect,
                    color,
                    material,
                    ..
                } => {
                    let pipeline = self.solid_pipeline(material)?;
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
                            batch.append(vertices, None)?;
                        }
                        _ => batches.push(DrawBatch {
                            pipeline,
                            descriptor_set: None,
                            vertices,
                            indices: None,
                            params: [0.0; 8],
                            push_constants: None,
                        }),
                    }
                }
                DrawCommand::ShaderQuad {
                    rect,
                    color,
                    material,
                    params,
                    ..
                } => {
                    let pipeline = self.solid_pipeline(material)?;
                    let mut vertices = Vec::new();
                    push_quad(&mut vertices, rect, color, width, height);
                    if vertices.is_empty() {
                        continue;
                    }
                    match batches.last_mut() {
                        Some(batch)
                            if batch.descriptor_set.is_none()
                                && batch.pipeline.pipeline == pipeline.pipeline
                                && batch.params == params =>
                        {
                            batch.append(vertices, None)?;
                        }
                        _ => batches.push(DrawBatch {
                            pipeline,
                            descriptor_set: None,
                            vertices,
                            indices: None,
                            params,
                            push_constants: None,
                        }),
                    }
                }
                DrawCommand::Texture {
                    rect,
                    source,
                    texture,
                    tint,
                    ..
                } => {
                    let descriptor_set = self.textures.descriptor_set(texture)?;
                    let uv = texture_uv(source, self.textures.texture_size(texture));
                    let mut vertices = Vec::new();
                    push_textured_quad(&mut vertices, rect, uv, tint, width, height);
                    if vertices.is_empty() {
                        continue;
                    }
                    match batches.last_mut() {
                        Some(batch) if batch.descriptor_set == Some(descriptor_set) => {
                            batch.append(vertices, None)?;
                        }
                        _ => batches.push(DrawBatch {
                            pipeline: self.textures.pipeline().binding(),
                            descriptor_set: Some(descriptor_set),
                            vertices,
                            indices: None,
                            params: [0.0; 8],
                            push_constants: None,
                        }),
                    }
                }
                DrawCommand::Text {
                    color, material, ..
                } => {
                    let Some(glyphs) = layouts[index].take() else {
                        continue;
                    };
                    let Some(descriptor_set) = text_descriptor else {
                        continue;
                    };
                    let pipeline = self.text_pipeline(material)?;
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
                        Some(batch)
                            if batch.descriptor_set == Some(descriptor_set)
                                && batch.pipeline.pipeline == pipeline.pipeline =>
                        {
                            batch.append(vertices, None)?;
                        }
                        _ => batches.push(DrawBatch {
                            pipeline,
                            descriptor_set: Some(descriptor_set),
                            vertices,
                            indices: None,
                            params: [0.0; 8],
                            push_constants: None,
                        }),
                    }
                }
                DrawCommand::Custom {
                    vertices,
                    indices,
                    material,
                    ..
                } => {
                    // An empty vertex or index list has no topology to draw;
                    // skipping matches empty Quad/Text semantics.
                    if vertices.is_empty() || indices.is_empty() {
                        continue;
                    }
                    let pipeline = self.solid_pipeline(material)?;
                    let vertices = custom_vertices(&vertices, &indices, width, height)?;
                    match batches.last_mut() {
                        Some(batch)
                            if batch.descriptor_set.is_none()
                                && batch.pipeline.pipeline == pipeline.pipeline =>
                        {
                            batch.append(vertices, Some(&indices))?;
                        }
                        _ => batches.push(DrawBatch {
                            pipeline,
                            descriptor_set: None,
                            vertices,
                            indices: Some(indices),
                            params: [0.0; 8],
                            push_constants: None,
                        }),
                    }
                }
            }
        }
        for batch in &mut batches {
            batch.push_constants = Some(frame_push_constants(
                self.frame_time.get(),
                width,
                height,
                &batch.params,
            ));
        }
        Ok(batches)
    }

    fn solid_pipeline(&self, material: MaterialId) -> Result<PipelineBinding<'a>, VulkanError> {
        if material == self.material() {
            Ok(self.solid.binding())
        } else {
            self.custom
                .get(&material)
                .map(|custom| custom.solid.binding())
                .ok_or(VulkanError::UnknownMaterial(material))
        }
    }

    fn text_pipeline(&self, material: MaterialId) -> Result<PipelineBinding<'a>, VulkanError> {
        if material == self.material() {
            Ok(self.text.pipeline())
        } else {
            self.custom
                .get(&material)
                .map(|custom| custom.text.binding())
                .ok_or(VulkanError::UnknownMaterial(material))
        }
    }
}

/// Packs the 48-byte block shared by all pipelines: seconds, physical width,
/// physical height, one reserved float, then eight per-object shader
/// parameters. Shaders read this with a matching `layout(push_constant)`
/// block; built-in pipelines ignore it.
fn frame_push_constants(time: f32, width: u32, height: u32, params: &[f32; 8]) -> [u8; 48] {
    let mut bytes = [0u8; 48];
    bytes[0..4].copy_from_slice(&time.to_le_bytes());
    bytes[4..8].copy_from_slice(&(width as f32).to_le_bytes());
    bytes[8..12].copy_from_slice(&(height as f32).to_le_bytes());
    bytes[12..16].copy_from_slice(&0.0f32.to_le_bytes());
    for (index, value) in params.iter().enumerate() {
        let offset = 16 + index * 4;
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// Converts a custom command's logical pixel geometry into clip space and
/// validates it before any Vulkan call. Positions use the same top-left scene
/// coordinates as quads, so `Scene::translated`/`Scene::scaled` stay correct.
fn custom_vertices(
    vertices: &[Vertex],
    indices: &[u32],
    width: u32,
    height: u32,
) -> Result<Vec<Vertex>, VulkanError> {
    for (index, vertex) in vertices.iter().enumerate() {
        let finite = vertex.position.iter().all(|value| value.is_finite())
            && vertex.uv.iter().all(|value| value.is_finite())
            && vertex.color.iter().all(|value| value.is_finite());
        if !finite {
            return Err(VulkanError::InvalidCustomVertex(index));
        }
    }
    for &index in indices {
        let in_bounds = usize::try_from(index).is_ok_and(|index| index < vertices.len());
        if !in_bounds {
            return Err(VulkanError::IndexOutOfBounds {
                index,
                vertex_count: vertices.len(),
            });
        }
    }

    let width = width as f32;
    let height = height as f32;
    Ok(vertices
        .iter()
        .map(|vertex| Vertex {
            position: [
                2.0 * vertex.position[0] / width - 1.0,
                2.0 * vertex.position[1] / height - 1.0,
            ],
            uv: vertex.uv,
            color: vertex.color,
        })
        .collect())
}

fn push_quad(vertices: &mut Vec<Vertex>, rect: Rect, color: Color, width: u32, height: u32) {
    push_textured_quad(vertices, rect, [0.0, 0.0, 1.0, 1.0], color, width, height);
}

/// Normalizes a texture-pixel source rectangle into the `[u0, v0, u1, v1]`
/// range. A missing, empty, non-finite or out-of-range source falls back to the
/// whole texture, and a known texture size clamps the rectangle to its bounds.
fn texture_uv(source: Option<Rect>, size: Option<(u32, u32)>) -> [f32; 4] {
    let full = [0.0, 0.0, 1.0, 1.0];
    let Some(source) = source else {
        return full;
    };
    let Some((width, height)) = size else {
        return full;
    };
    if width == 0 || height == 0 || !source.is_finite() || source.is_empty() {
        return full;
    }
    let width = width as f32;
    let height = height as f32;
    let left = source.x.clamp(0.0, width);
    let top = source.y.clamp(0.0, height);
    let right = (source.x + source.width).clamp(0.0, width);
    let bottom = (source.y + source.height).clamp(0.0, height);
    if right <= left || bottom <= top {
        return full;
    }
    [left / width, top / height, right / width, bottom / height]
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
    use super::{SceneRenderer, texture_uv};
    use crate::{
        Color, DrawCommand, MaterialId, OffscreenTarget, Scene, TextureId, Vertex, VulkanContext,
        VulkanError,
    };
    use ash::vk;
    use ouroboroswm_core::{Point, Rect};

    const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

    const CUSTOM_VERTEX_SPV: &[u8] = include_bytes!("../tests/shaders/custom.vert.spv");
    const CUSTOM_FRAGMENT_SPV: &[u8] = include_bytes!("../tests/shaders/custom.frag.spv");
    const SEA_VERTEX_SPV: &[u8] = include_bytes!("../../../assets/shaders/sea.vert.spv");
    const SEA_FRAGMENT_SPV: &[u8] = include_bytes!("../../../assets/shaders/sea.frag.spv");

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

    fn custom_quad(rect: Rect, color: Color, material: MaterialId, z: i32) -> DrawCommand {
        let color = [color.r, color.g, color.b, color.a];
        let (left, top) = (rect.x, rect.y);
        let (right, bottom) = (rect.x + rect.width, rect.y + rect.height);
        let vertex = |position| Vertex {
            position,
            uv: [0.0, 0.0],
            color,
        };
        DrawCommand::Custom {
            vertices: [[left, top], [right, top], [right, bottom], [left, bottom]]
                .map(vertex)
                .to_vec(),
            indices: vec![0, 1, 2, 0, 2, 3],
            material,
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
    fn renders_custom_triangle_and_quad_in_scene_pixels() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 16, 16, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();

        let triangle = DrawCommand::Custom {
            vertices: vec![
                Vertex {
                    position: [0.0, 0.0],
                    uv: [0.0, 0.0],
                    color: [1.0, 0.0, 0.0, 1.0],
                },
                Vertex {
                    position: [16.0, 0.0],
                    uv: [1.0, 0.0],
                    color: [1.0, 0.0, 0.0, 1.0],
                },
                Vertex {
                    position: [0.0, 16.0],
                    uv: [0.0, 1.0],
                    color: [1.0, 0.0, 0.0, 1.0],
                },
            ],
            indices: vec![0, 1, 2],
            material: MaterialId::from_raw(0),
            z: 0,
        };
        let mut scene = Scene::new();
        scene.push(triangle);
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(12, 12).unwrap(), [0, 0, 0, 255], 1);

        let mut scene = Scene::new();
        scene.push(custom_quad(
            Rect::new(4.0, 4.0, 8.0, 8.0),
            Color::from_rgba8(0, 255, 0, 255),
            MaterialId::from_raw(0),
            0,
        ));
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(8, 8).unwrap(), [0, 255, 0, 255], 1);
        // (5, 11) is only covered by the second indexed triangle, so a plain
        // six-vertex draw would miss it.
        assert_rgba(frame.pixel_rgba(5, 11).unwrap(), [0, 255, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [0, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(13, 13).unwrap(), [0, 0, 0, 255], 1);
    }

    #[test]
    fn custom_geometry_composes_in_z_order_with_quads_and_textures() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 16, 16, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let texture = checker_texture(&mut renderer);

        let mut scene = Scene::new();
        scene.push(DrawCommand::Texture {
            source: None,
            rect: Rect::new(0.0, 0.0, 16.0, 16.0),
            texture,
            tint: Color::WHITE,
            z: 0,
        });
        scene.push(custom_quad(
            Rect::new(0.0, 0.0, 16.0, 16.0),
            Color::from_rgba8(0, 255, 0, 255),
            MaterialId::from_raw(0),
            1,
        ));
        scene.push(quad(
            Rect::new(0.0, 0.0, 8.0, 8.0),
            Color::from_rgba8(0, 0, 255, 255),
            2,
        ));
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [0, 0, 255, 255], 1);
        assert_rgba(frame.pixel_rgba(12, 12).unwrap(), [0, 255, 0, 255], 1);
    }

    #[test]
    fn empty_custom_geometry_is_skipped() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        // Empty vertices and indices, and empty on either side, are skipped
        // without resolving the (unknown) material.
        scene.push(DrawCommand::Custom {
            vertices: Vec::new(),
            indices: Vec::new(),
            material: MaterialId::from_raw(0),
            z: 0,
        });
        scene.push(DrawCommand::Custom {
            vertices: Vec::new(),
            indices: vec![0],
            material: MaterialId::from_raw(42),
            z: 1,
        });
        scene.push(DrawCommand::Custom {
            vertices: vec![Vertex {
                position: [0.0, 0.0],
                uv: [0.0, 0.0],
                color: [1.0; 4],
            }],
            indices: Vec::new(),
            material: MaterialId::from_raw(42),
            z: 2,
        });
        let frame = renderer
            .render(&target, &scene, Color::from_rgba8(4, 5, 6, 255))
            .unwrap();
        assert_rgba(frame.pixel_rgba(4, 4).unwrap(), [4, 5, 6, 255], 1);
    }

    #[test]
    fn rejects_out_of_range_custom_indices() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::Custom {
            vertices: vec![
                Vertex {
                    position: [0.0, 0.0],
                    uv: [0.0, 0.0],
                    color: [1.0; 4],
                },
                Vertex {
                    position: [8.0, 0.0],
                    uv: [1.0, 0.0],
                    color: [1.0; 4],
                },
                Vertex {
                    position: [0.0, 8.0],
                    uv: [0.0, 1.0],
                    color: [1.0; 4],
                },
            ],
            indices: vec![0, 1, 3],
            material: MaterialId::from_raw(0),
            z: 0,
        });
        assert!(matches!(
            renderer.render(&target, &scene, Color::BLACK),
            Err(VulkanError::IndexOutOfBounds {
                index: 3,
                vertex_count: 3
            })
        ));
    }

    #[test]
    fn rejects_non_finite_custom_vertices() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::Custom {
            vertices: vec![
                Vertex {
                    position: [f32::NAN, 0.0],
                    uv: [0.0, 0.0],
                    color: [1.0; 4],
                },
                Vertex {
                    position: [8.0, 0.0],
                    uv: [1.0, 0.0],
                    color: [1.0; 4],
                },
                Vertex {
                    position: [0.0, 8.0],
                    uv: [0.0, 1.0],
                    color: [1.0; 4],
                },
            ],
            indices: vec![0, 1, 2],
            material: MaterialId::from_raw(0),
            z: 0,
        });
        assert!(matches!(
            renderer.render(&target, &scene, Color::BLACK),
            Err(VulkanError::InvalidCustomVertex(0))
        ));
    }

    #[test]
    fn rejects_unknown_material_on_custom_geometry() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(custom_quad(
            Rect::new(0.0, 0.0, 8.0, 8.0),
            Color::WHITE,
            MaterialId::from_raw(99),
            0,
        ));
        assert!(matches!(
            renderer.render(&target, &scene, Color::BLACK),
            Err(VulkanError::UnknownMaterial(id)) if id == MaterialId::from_raw(99)
        ));
    }

    #[test]
    fn custom_geometry_uses_the_custom_material_pipeline() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 16, 16, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let custom = renderer
            .register_material(CUSTOM_VERTEX_SPV, CUSTOM_FRAGMENT_SPV, "main", "main")
            .unwrap();
        let mut scene = Scene::new();
        scene.push(custom_quad(
            Rect::new(0.0, 0.0, 16.0, 16.0),
            Color::from_rgba8(10, 20, 30, 255),
            custom,
            0,
        ));
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        // The custom fragment shader rotates RGB: (10, 20, 30) -> (30, 10, 20).
        assert_rgba(frame.pixel_rgba(8, 8).unwrap(), [30, 10, 20, 255], 1);
    }

    #[test]
    fn custom_geometry_batches_with_quads_of_the_same_material() {
        let Some(context) = context() else {
            return;
        };
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(quad(Rect::new(0.0, 0.0, 8.0, 8.0), Color::WHITE, 0));
        scene.push(custom_quad(
            Rect::new(8.0, 8.0, 8.0, 8.0),
            Color::WHITE,
            MaterialId::from_raw(0),
            1,
        ));

        let batches = renderer.batches(&scene, 16, 16).unwrap();
        assert_eq!(batches.len(), 1, "same material must stay in one batch");
        assert_eq!(batches[0].vertices.len(), 10);
        assert_eq!(batches[0].draw_count(), 12);
        let indices = batches[0].indices.as_ref().unwrap();
        assert_eq!(indices[..6], [0, 1, 2, 3, 4, 5]);
        assert_eq!(indices[6..], [6, 7, 8, 6, 8, 9]);
    }

    #[test]
    fn text_accepts_a_custom_material_and_binds_the_glyph_atlas() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 96, 48, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let custom = renderer
            .register_material(CUSTOM_VERTEX_SPV, CUSTOM_FRAGMENT_SPV, "main", "main")
            .unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::Text {
            origin: Point::new(4.0, 4.0),
            text: "Z".into(),
            size: 28.0,
            color: Color::from_rgba8(255, 0, 0, 255),
            material: custom,
            z: 0,
        });
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();

        // custom.frag ignores the atlas and outputs (b, r, g) of the vertex
        // color, so the glyph quads are painted green.
        let mut green = 0;
        for y in 0..48 {
            for x in 0..96 {
                let [red, green_channel, blue, _] = frame.pixel_rgba(x, y).unwrap();
                if green_channel > 200 && red < 64 && blue < 64 {
                    green += 1;
                }
            }
        }
        assert!(
            green > 20,
            "expected custom-material text pixels, got {green}"
        );
    }

    #[test]
    fn rejects_unknown_material_on_text() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 32, 32, FORMAT).unwrap();
        let renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::Text {
            origin: Point::new(0.0, 0.0),
            text: "X".into(),
            size: 16.0,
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
    fn animated_material_reads_the_frame_clock_push_constant() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 32, 32, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let sea = renderer
            .register_material(SEA_VERTEX_SPV, SEA_FRAGMENT_SPV, "main", "main")
            .unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::ShaderQuad {
            rect: Rect::new(0.0, 0.0, 32.0, 32.0),
            color: Color::WHITE,
            material: sea,
            params: [1.0, 3.4, 0.62, 1.25, 0.18, 0.55, 1.05, 0.0],
            scale: 1.0,
            z: 0,
        });

        renderer.set_frame_time(0.0);
        assert_eq!(renderer.frame_time(), 0.0);
        let first = renderer
            .render(&target, &scene, Color::BLACK)
            .unwrap()
            .pixel_rgba(16, 16)
            .unwrap();

        renderer.set_frame_time(2.5);
        let second = renderer
            .render(&target, &scene, Color::BLACK)
            .unwrap()
            .pixel_rgba(16, 16)
            .unwrap();
        assert_ne!(
            first, second,
            "the sea shader must animate from the frame push constant"
        );

        let mut restyled = Scene::new();
        restyled.push(DrawCommand::ShaderQuad {
            rect: Rect::new(0.0, 0.0, 32.0, 32.0),
            color: Color::WHITE,
            material: sea,
            params: [0.0, 9.0, 2.5, 3.0, 1.0, 0.1, 1.6, 0.0],
            scale: 1.0,
            z: 0,
        });
        renderer.set_frame_time(0.0);
        let styled = renderer
            .render(&target, &restyled, Color::BLACK)
            .unwrap()
            .pixel_rgba(16, 16)
            .unwrap();
        assert_ne!(
            first, styled,
            "style-driven shader parameters must reach the material"
        );
    }

    #[test]
    fn half_resolution_material_composites_through_a_texture() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 32, 32, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let sea = renderer
            .register_material(SEA_VERTEX_SPV, SEA_FRAGMENT_SPV, "main", "main")
            .unwrap();
        let mut scene = Scene::new();
        scene.push(DrawCommand::ShaderQuad {
            rect: Rect::new(0.0, 0.0, 32.0, 32.0),
            color: Color::WHITE,
            material: sea,
            params: [1.0, 3.4, 0.62, 1.25, 0.18, 0.55, 1.05, 0.0],
            scale: 0.5,
            z: 0,
        });

        let prepared = renderer.prepare_scene(&scene).unwrap();
        assert_eq!(renderer.low_res.len(), 1, "one low-res target is cached");
        assert!(
            matches!(
                prepared.commands(),
                [DrawCommand::Texture {
                    texture: _,
                    rect,
                    ..
                }] if *rect == Rect::new(0.0, 0.0, 32.0, 32.0)
            ),
            "a scaled shader command becomes a textured quad"
        );

        let frame = renderer.render(&target, &prepared, Color::BLACK).unwrap();
        assert_ne!(
            frame.pixel_rgba(16, 16).unwrap()[0..3],
            [0, 0, 0],
            "the low-res material must still paint the desktop"
        );

        // Reusing the same key must not allocate another target.
        let _ = renderer.prepare_scene(&scene).unwrap();
        assert_eq!(renderer.low_res.len(), 1);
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
            source: None,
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
    fn texture_source_rect_crops_instead_of_stretching() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let mut renderer = SceneRenderer::new(&context, FORMAT).unwrap();
        let texture = checker_texture(&mut renderer);
        let mut scene = Scene::new();
        // Only the right column (green top, white bottom) is sampled, and it
        // fills the whole 4x4 destination: the left column must not appear.
        scene.push(DrawCommand::Texture {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            source: Some(Rect::new(1.0, 0.0, 1.0, 2.0)),
            texture,
            tint: Color::WHITE,
            z: 0,
        });
        let frame = renderer.render(&target, &scene, Color::BLACK).unwrap();
        assert_rgba(frame.pixel_rgba(0, 0).unwrap(), [0, 255, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(3, 0).unwrap(), [0, 255, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(0, 3).unwrap(), [255, 255, 255, 255], 1);
        assert_rgba(frame.pixel_rgba(3, 3).unwrap(), [255, 255, 255, 255], 1);
    }

    #[test]
    fn texture_source_normalization_clamps_and_falls_back() {
        assert_eq!(texture_uv(None, Some((10, 20))), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(
            texture_uv(Some(Rect::new(0.0, 0.0, 10.0, 20.0)), Some((10, 20))),
            [0.0, 0.0, 1.0, 1.0]
        );
        // Out-of-bounds parts are clamped, an entirely outside rect falls back.
        assert_eq!(
            texture_uv(Some(Rect::new(-5.0, 10.0, 10.0, 20.0)), Some((10, 20))),
            [0.0, 0.5, 0.5, 1.0]
        );
        assert_eq!(
            texture_uv(Some(Rect::new(50.0, 0.0, 10.0, 10.0)), Some((10, 20))),
            [0.0, 0.0, 1.0, 1.0]
        );
        // Unknown texture size, empty and non-finite rects use the full texture.
        assert_eq!(
            texture_uv(Some(Rect::new(1.0, 1.0, 2.0, 2.0)), None),
            [0.0, 0.0, 1.0, 1.0]
        );
        assert_eq!(
            texture_uv(Some(Rect::new(1.0, 1.0, 0.0, 2.0)), Some((10, 20))),
            [0.0, 0.0, 1.0, 1.0]
        );
        assert_eq!(
            texture_uv(Some(Rect::new(f32::NAN, 0.0, 2.0, 2.0)), Some((10, 20))),
            [0.0, 0.0, 1.0, 1.0]
        );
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
            source: None,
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
            source: None,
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
            source: None,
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
            source: None,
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
