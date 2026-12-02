//! Vulkan/SPIR-V renderer foundations.
//!
//! This crate owns the renderer-independent scene description and the material
//! registry. A future `ash` backend consumes the same display list; it must not
//! read WM state directly.

use std::collections::HashMap;
use std::fmt;

use ouroboroswm_core::{Point, Rect};
use thiserror::Error;

/// Vulkan/ash pipeline bootstrap. Isolated because Vulkan handle management is
/// inherently `unsafe`; the rest of the renderer stays safe.
#[allow(unsafe_code)]
mod gpu;
#[allow(unsafe_code)]
pub mod offscreen;
#[allow(unsafe_code)]
pub mod swapchain;
#[allow(unsafe_code)]
pub mod texture;
#[allow(unsafe_code)]
pub mod vulkan;

#[allow(unsafe_code)]
mod pass;
mod scene;
mod text;

pub use offscreen::{OffscreenTarget, RenderedFrame};
pub use scene::SceneRenderer;
pub use swapchain::Swapchain;
pub use texture::{DmabufImage, DmabufPlane, TextureId, TextureRenderer};
pub use vulkan::{GraphicsPipeline, VulkanContext, VulkanError};

/// Default 8-bit format for offscreen frames and pipelines.
pub const DEFAULT_FORMAT: ash::vk::Format = ash::vk::Format::B8G8R8A8_UNORM;

/// RGBA color in linear-ish 0..=1 space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0, 1.0);
    pub const BLACK: Self = Self::new(0.0, 0.0, 0.0, 1.0);
    pub const TRANSPARENT: Self = Self::new(0.0, 0.0, 0.0, 0.0);

    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::new(
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            f32::from(a) / 255.0,
        )
    }

    /// Parses `#RRGGBB` or `#RRGGBBAA` (the `#` is optional).
    pub fn from_hex(hex: &str) -> Result<Self, ColorError> {
        let hex = hex.strip_prefix('#').unwrap_or(hex);
        let bytes = match hex.len() {
            6 => [&hex[0..2], &hex[2..4], &hex[4..6], "ff"].map(str::to_owned),
            8 => [
                hex[0..2].to_owned(),
                hex[2..4].to_owned(),
                hex[4..6].to_owned(),
                hex[6..8].to_owned(),
            ],
            _ => return Err(ColorError::InvalidLength(hex.len())),
        };

        let mut channels = [0_u8; 4];
        for (channel, byte) in channels.iter_mut().zip(bytes) {
            *channel = u8::from_str_radix(&byte, 16).map_err(|_| ColorError::InvalidDigit)?;
        }
        Ok(Self::from_rgba8(
            channels[0],
            channels[1],
            channels[2],
            channels[3],
        ))
    }
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ColorError {
    #[error("color must have 6 or 8 hex digits, got {0}")]
    InvalidLength(usize),
    #[error("color contains a non-hex digit")]
    InvalidDigit,
}

/// A registered pipeline/material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MaterialId(u64);

impl MaterialId {
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for MaterialId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A single SPIR-V entry point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryPoint {
    pub name: String,
    pub execution_model: u32,
    pub id: u32,
    pub interface: Vec<u32>,
}

pub const EXECUTION_MODEL_VERTEX: u32 = 0;
pub const EXECUTION_MODEL_FRAGMENT: u32 = 4;

/// Validated SPIR-V module words plus parsed entry points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpirvModule {
    words: Vec<u32>,
    entry_points: Vec<EntryPoint>,
    bound: u32,
}

impl SpirvModule {
    /// Parses a SPIR-V binary. Validation is intentionally shallow but fail-fast:
    /// header, word alignment, instruction bounds, IDs and entry points.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SpirvError> {
        if !bytes.len().is_multiple_of(4) {
            return Err(SpirvError::NotWordAligned(bytes.len()));
        }
        let (chunks, _) = bytes.as_chunks::<4>();
        let words = chunks
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect::<Vec<_>>();
        Self::from_words(&words)
    }

    pub fn from_words(words: &[u32]) -> Result<Self, SpirvError> {
        const MAGIC: u32 = 0x0723_0203;
        if words.len() < 5 {
            return Err(SpirvError::TooShort);
        }
        if words[0] != MAGIC {
            return Err(SpirvError::InvalidMagic(words[0]));
        }
        let version = words[1];
        let major = (version >> 16) & 0xff;
        let minor = (version >> 8) & 0xff;
        if major != 1 || minor > 6 {
            return Err(SpirvError::UnsupportedVersion(version));
        }
        let bound = words[3];
        if bound == 0 {
            return Err(SpirvError::InvalidBound(bound));
        }

        let mut entry_points = Vec::new();
        let mut offset = 5;
        while offset < words.len() {
            let first = words[offset];
            let opcode = first & 0xffff;
            let word_count = usize::try_from(first >> 16).unwrap_or(usize::MAX);
            if word_count == 0 {
                return Err(SpirvError::InvalidInstruction(offset));
            }
            let end = offset
                .checked_add(word_count)
                .ok_or(SpirvError::TruncatedInstruction(offset))?;
            if end > words.len() {
                return Err(SpirvError::TruncatedInstruction(offset));
            }

            if opcode == 15 {
                if word_count < 4 {
                    return Err(SpirvError::InvalidEntryPoint);
                }
                let execution_model = words[offset + 1];
                let id = words[offset + 2];
                if id >= bound {
                    return Err(SpirvError::InvalidId { id, bound });
                }
                let operands = &words[offset + 3..end];
                let (name, consumed) = decode_spirv_string(operands)?;
                let interface = &operands[consumed..];
                for interface_id in interface {
                    if *interface_id >= bound {
                        return Err(SpirvError::InvalidId {
                            id: *interface_id,
                            bound,
                        });
                    }
                }
                entry_points.push(EntryPoint {
                    name,
                    execution_model,
                    id,
                    interface: interface.to_vec(),
                });
            }

            offset = end;
        }

        Ok(Self {
            words: words.to_vec(),
            entry_points,
            bound,
        })
    }

    #[must_use]
    pub fn words(&self) -> &[u32] {
        &self.words
    }

    #[must_use]
    pub fn entry_points(&self) -> &[EntryPoint] {
        &self.entry_points
    }

    #[must_use]
    pub fn bound(&self) -> u32 {
        self.bound
    }

    #[must_use]
    pub fn entry_point(&self, name: &str) -> Option<&EntryPoint> {
        self.entry_points.iter().find(|entry| entry.name == name)
    }

    #[must_use]
    pub fn has_entry_point(&self, name: &str) -> bool {
        self.entry_point(name).is_some()
    }
}

fn decode_spirv_string(words: &[u32]) -> Result<(String, usize), SpirvError> {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for (word_index, word) in words.iter().enumerate() {
        for byte in word.to_le_bytes() {
            if byte == 0 {
                let name = String::from_utf8(bytes).map_err(|_| SpirvError::InvalidUtf8)?;
                return Ok((name, word_index + 1));
            }
            bytes.push(byte);
        }
    }
    Err(SpirvError::UnterminatedString)
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum SpirvError {
    #[error("SPIR-V byte length {0} is not a multiple of 4")]
    NotWordAligned(usize),
    #[error("SPIR-V module is shorter than its 5-word header")]
    TooShort,
    #[error("invalid SPIR-V magic 0x{0:08x}")]
    InvalidMagic(u32),
    #[error("unsupported SPIR-V version 0x{0:08x}")]
    UnsupportedVersion(u32),
    #[error("invalid SPIR-V bound {0}")]
    InvalidBound(u32),
    #[error("invalid SPIR-V instruction at word {0}")]
    InvalidInstruction(usize),
    #[error("truncated SPIR-V instruction at word {0}")]
    TruncatedInstruction(usize),
    #[error("invalid SPIR-V entry point instruction")]
    InvalidEntryPoint,
    #[error("SPIR-V string is not valid UTF-8")]
    InvalidUtf8,
    #[error("SPIR-V string is not null-terminated")]
    UnterminatedString,
    #[error("SPIR-V ID {id} is outside the module bound {bound}")]
    InvalidId { id: u32, bound: u32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Topology {
    #[default]
    TriangleList,
    TriangleStrip,
}

/// A material is a validated pair of SPIR-V entry points plus pipeline state.
#[derive(Clone, Debug)]
pub struct Material {
    id: MaterialId,
    vertex_module: SpirvModule,
    fragment_module: SpirvModule,
    vertex_entry: String,
    fragment_entry: String,
    topology: Topology,
}

impl Material {
    /// Builds a material whose vertex and fragment entry points live in the
    /// same SPIR-V module (useful for tiny/test shaders).
    pub fn new(
        id: MaterialId,
        module: SpirvModule,
        vertex_entry: impl Into<String>,
        fragment_entry: impl Into<String>,
    ) -> Result<Self, MaterialError> {
        let vertex_entry = vertex_entry.into();
        let fragment_entry = fragment_entry.into();
        validate_entry(&module, &vertex_entry, EXECUTION_MODEL_VERTEX)?;
        validate_entry(&module, &fragment_entry, EXECUTION_MODEL_FRAGMENT)?;
        Ok(Self {
            id,
            vertex_module: module.clone(),
            fragment_module: module,
            vertex_entry,
            fragment_entry,
            topology: Topology::TriangleList,
        })
    }

    /// Builds a material from separately compiled vertex and fragment modules.
    pub fn from_stages(
        id: MaterialId,
        vertex_module: SpirvModule,
        fragment_module: SpirvModule,
        vertex_entry: impl Into<String>,
        fragment_entry: impl Into<String>,
    ) -> Result<Self, MaterialError> {
        let vertex_entry = vertex_entry.into();
        let fragment_entry = fragment_entry.into();
        validate_entry(&vertex_module, &vertex_entry, EXECUTION_MODEL_VERTEX)?;
        validate_entry(&fragment_module, &fragment_entry, EXECUTION_MODEL_FRAGMENT)?;
        Ok(Self {
            id,
            vertex_module,
            fragment_module,
            vertex_entry,
            fragment_entry,
            topology: Topology::TriangleList,
        })
    }

    #[must_use]
    pub const fn id(&self) -> MaterialId {
        self.id
    }

    #[must_use]
    pub fn vertex_module(&self) -> &SpirvModule {
        &self.vertex_module
    }

    #[must_use]
    pub fn fragment_module(&self) -> &SpirvModule {
        &self.fragment_module
    }

    /// The vertex module; kept as a compatibility accessor for single-module
    /// materials.
    #[must_use]
    pub fn module(&self) -> &SpirvModule {
        &self.vertex_module
    }

    #[must_use]
    pub fn vertex_entry(&self) -> &str {
        &self.vertex_entry
    }

    #[must_use]
    pub fn fragment_entry(&self) -> &str {
        &self.fragment_entry
    }

    #[must_use]
    pub const fn topology(&self) -> Topology {
        self.topology
    }

    #[must_use]
    pub const fn with_topology(mut self, topology: Topology) -> Self {
        self.topology = topology;
        self
    }
}

fn validate_entry(
    module: &SpirvModule,
    name: &str,
    expected_model: u32,
) -> Result<(), MaterialError> {
    let entry = module
        .entry_point(name)
        .ok_or_else(|| MaterialError::MissingEntryPoint(name.to_owned()))?;
    if entry.execution_model != expected_model {
        return Err(MaterialError::WrongExecutionModel {
            name: name.to_owned(),
            expected: expected_model,
            actual: entry.execution_model,
        });
    }
    Ok(())
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum MaterialError {
    #[error("entry point '{0}' not found in SPIR-V module")]
    MissingEntryPoint(String),
    #[error("entry point '{name}' has execution model {actual}, expected {expected}")]
    WrongExecutionModel {
        name: String,
        expected: u32,
        actual: u32,
    },
    #[error("material {0} not found")]
    NotFound(MaterialId),
}

/// Registry that guarantees unique material IDs.
#[derive(Debug, Default)]
pub struct MaterialRegistry {
    materials: HashMap<MaterialId, Material>,
    next_id: u64,
}

impl MaterialRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a material with the next free ID.
    pub fn register(
        &mut self,
        module: SpirvModule,
        vertex_entry: impl Into<String>,
        fragment_entry: impl Into<String>,
    ) -> Result<MaterialId, MaterialError> {
        let id = MaterialId::from_raw(self.next_id);
        let material = Material::new(id, module, vertex_entry, fragment_entry)?;
        self.next_id += 1;
        self.materials.insert(id, material);
        Ok(id)
    }

    /// Registers separately compiled vertex and fragment modules.
    pub fn register_stages(
        &mut self,
        vertex_module: SpirvModule,
        fragment_module: SpirvModule,
        vertex_entry: impl Into<String>,
        fragment_entry: impl Into<String>,
    ) -> Result<MaterialId, MaterialError> {
        let id = MaterialId::from_raw(self.next_id);
        let material = Material::from_stages(
            id,
            vertex_module,
            fragment_module,
            vertex_entry,
            fragment_entry,
        )?;
        self.next_id += 1;
        self.materials.insert(id, material);
        Ok(id)
    }

    pub fn get(&self, id: MaterialId) -> Result<&Material, MaterialError> {
        self.materials.get(&id).ok_or(MaterialError::NotFound(id))
    }

    pub fn remove(&mut self, id: MaterialId) -> Result<Material, MaterialError> {
        self.materials
            .remove(&id)
            .ok_or(MaterialError::NotFound(id))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.materials.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.materials.is_empty()
    }
}

/// Vertex layout shared by the single Vulkan pipeline.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Vertex {
    pub position: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

/// Renderer-independent draw command.
#[derive(Clone, Debug, PartialEq)]
pub enum DrawCommand {
    Quad {
        rect: Rect,
        color: Color,
        material: MaterialId,
        z: i32,
    },
    /// A quad with up to eight per-object shader parameters.
    ///
    /// The parameters are appended to the frame push-constant block after the
    /// clock/size values, so a custom material can expose tunables through the
    /// style cascade without a new descriptor set or uniform buffer. Built-in
    /// pipelines ignore them.
    ShaderQuad {
        rect: Rect,
        color: Color,
        material: MaterialId,
        params: [f32; 8],
        /// Fraction of the target resolution used to evaluate the material.
        /// Values below `1.0` are rendered into an offscreen texture and
        /// composited with linear filtering; `1.0` renders directly.
        scale: f32,
        z: i32,
    },
    /// Single-line (or `\n`-separated) text drawn with the built-in glyph
    /// atlas. `origin` is the top-left corner of the first line box, `size` is
    /// the pixel size, and `material` may be [`crate::SceneRenderer::material`]
    /// or a registered custom material. Custom text pipelines receive the glyph
    /// atlas as a combined image sampler at set 0, binding 0. Glyphs are
    /// rasterized at the nearest whole-pixel size and cached per
    /// `(character, size)`.
    Text {
        origin: Point,
        text: String,
        size: f32,
        color: Color,
        material: MaterialId,
        z: i32,
    },
    /// Arbitrary indexed geometry drawn with `material` on the shared pipeline
    /// path. Vertices use the same top-left logical-pixel coordinates as
    /// [`DrawCommand::Quad`]; the renderer converts them to clip space.
    /// Empty vertex or index lists are skipped. Out-of-range indices and
    /// non-finite vertex data fail the frame with a [`VulkanError`].
    Custom {
        vertices: Vec<Vertex>,
        indices: Vec<u32>,
        material: MaterialId,
        z: i32,
    },
    /// A rectangle sampled from an uploaded texture, tinted by `tint`.
    ///
    /// `source` optionally selects a sub-rectangle of the texture, in texture
    /// pixels (top-left origin), which is stretched into `rect`. It is used to
    /// crop client CSD shadow margins down to the surface's window geometry
    /// instead of scaling the whole buffer into the window. `None` samples the
    /// whole texture.
    Texture {
        rect: Rect,
        source: Option<Rect>,
        texture: TextureId,
        tint: Color,
        z: i32,
    },
}

impl DrawCommand {
    /// Material for solid commands; `None` for textured commands, which use the
    /// texture pipeline instead.
    #[must_use]
    pub const fn material(&self) -> Option<MaterialId> {
        match self {
            Self::Quad { material, .. }
            | Self::ShaderQuad { material, .. }
            | Self::Text { material, .. }
            | Self::Custom { material, .. } => Some(*material),
            Self::Texture { .. } => None,
        }
    }

    #[must_use]
    pub const fn z(&self) -> i32 {
        match self {
            Self::Quad { z, .. }
            | Self::ShaderQuad { z, .. }
            | Self::Text { z, .. }
            | Self::Custom { z, .. } => *z,
            Self::Texture { z, .. } => *z,
        }
    }
}

/// Ordered display list produced by the WM/shell for one frame.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    commands: Vec<DrawCommand>,
}

impl Scene {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, command: DrawCommand) {
        self.commands.push(command);
    }

    #[must_use]
    pub fn commands(&self) -> &[DrawCommand] {
        &self.commands
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn clear(&mut self) {
        self.commands.clear();
    }

    /// Stable z-order sort. Equal `z` keeps insertion order.
    #[must_use]
    pub fn sorted(&self) -> Vec<DrawCommand> {
        let mut commands = self.commands.clone();
        commands.sort_by_key(DrawCommand::z);
        commands
    }

    /// Returns a copy shifted by `(dx, dy)` logical pixels.
    ///
    /// Quad/Texture rectangles and Text origins move; custom vertices are
    /// shifted in place. Z-order and the command count are preserved, so a
    /// per-output viewport is a translated copy of the shared desktop scene.
    #[must_use]
    pub fn translated(&self, dx: f32, dy: f32) -> Self {
        let rect = |rect: Rect| Rect::new(rect.x + dx, rect.y + dy, rect.width, rect.height);
        let commands = self
            .commands
            .iter()
            .map(|command| match command {
                DrawCommand::Quad {
                    rect: source,
                    color,
                    material,
                    z,
                } => DrawCommand::Quad {
                    rect: rect(*source),
                    color: *color,
                    material: *material,
                    z: *z,
                },
                DrawCommand::ShaderQuad {
                    rect: source,
                    color,
                    material,
                    params,
                    scale,
                    z,
                } => DrawCommand::ShaderQuad {
                    rect: rect(*source),
                    color: *color,
                    material: *material,
                    params: *params,
                    scale: *scale,
                    z: *z,
                },
                DrawCommand::Texture {
                    rect: source,
                    source: uv,
                    texture,
                    tint,
                    z,
                } => DrawCommand::Texture {
                    rect: rect(*source),
                    source: *uv,
                    texture: *texture,
                    tint: *tint,
                    z: *z,
                },
                DrawCommand::Text {
                    origin,
                    text,
                    size,
                    color,
                    material,
                    z,
                } => DrawCommand::Text {
                    origin: Point::new(origin.x + dx, origin.y + dy),
                    text: text.clone(),
                    size: *size,
                    color: *color,
                    material: *material,
                    z: *z,
                },
                DrawCommand::Custom {
                    vertices,
                    indices,
                    material,
                    z,
                } => DrawCommand::Custom {
                    vertices: vertices
                        .iter()
                        .map(|vertex| Vertex {
                            position: [vertex.position[0] + dx, vertex.position[1] + dy],
                            uv: vertex.uv,
                            color: vertex.color,
                        })
                        .collect(),
                    indices: indices.clone(),
                    material: *material,
                    z: *z,
                },
            })
            .collect();
        Self { commands }
    }

    /// Returns a copy scaled by `factor` around the scene origin.
    ///
    /// Used to map logical workspace coordinates onto a physical output whose
    /// scale is fractional (for example 1.25 or 1.5). A non-finite or
    /// non-positive factor yields an empty scene instead of NaN geometry.
    #[must_use]
    pub fn scaled(&self, factor: f32) -> Self {
        if !factor.is_finite() || factor <= 0.0 {
            return Self::new();
        }
        let rect = |rect: Rect| {
            Rect::new(
                rect.x * factor,
                rect.y * factor,
                rect.width * factor,
                rect.height * factor,
            )
        };
        let commands = self
            .commands
            .iter()
            .map(|command| match command {
                DrawCommand::Quad {
                    rect: source,
                    color,
                    material,
                    z,
                } => DrawCommand::Quad {
                    rect: rect(*source),
                    color: *color,
                    material: *material,
                    z: *z,
                },
                DrawCommand::ShaderQuad {
                    rect: source,
                    color,
                    material,
                    params,
                    scale,
                    z,
                } => DrawCommand::ShaderQuad {
                    rect: rect(*source),
                    color: *color,
                    material: *material,
                    params: *params,
                    scale: *scale,
                    z: *z,
                },
                DrawCommand::Texture {
                    rect: source,
                    source: uv,
                    texture,
                    tint,
                    z,
                } => DrawCommand::Texture {
                    rect: rect(*source),
                    source: *uv,
                    texture: *texture,
                    tint: *tint,
                    z: *z,
                },
                DrawCommand::Text {
                    origin,
                    text,
                    size,
                    color,
                    material,
                    z,
                } => DrawCommand::Text {
                    origin: Point::new(origin.x * factor, origin.y * factor),
                    text: text.clone(),
                    size: size * factor,
                    color: *color,
                    material: *material,
                    z: *z,
                },
                DrawCommand::Custom {
                    vertices,
                    indices,
                    material,
                    z,
                } => DrawCommand::Custom {
                    vertices: vertices
                        .iter()
                        .map(|vertex| Vertex {
                            position: [vertex.position[0] * factor, vertex.position[1] * factor],
                            uv: vertex.uv,
                            color: vertex.color,
                        })
                        .collect(),
                    indices: indices.clone(),
                    material: *material,
                    z: *z,
                },
            })
            .collect();
        Self { commands }
    }

    /// Groups consecutive commands by material (or texture) after z-sorting.
    #[must_use]
    pub fn batches(&self) -> Vec<Batch> {
        let mut batches: Vec<Batch> = Vec::new();
        for command in self.sorted() {
            let same_batch = match (&command, batches.last()) {
                (DrawCommand::Texture { texture, .. }, Some(batch)) => {
                    batch.texture == Some(*texture)
                }
                (_, Some(batch)) => batch.texture.is_none() && batch.material == command.material(),
                (_, None) => false,
            };
            if same_batch {
                if let Some(batch) = batches.last_mut() {
                    batch.command_count += 1;
                }
                continue;
            }
            let (material, texture) = match command {
                DrawCommand::Texture { texture, .. } => (None, Some(texture)),
                _ => (command.material(), None),
            };
            batches.push(Batch {
                material,
                texture,
                command_count: 1,
            });
        }
        batches
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub material: Option<MaterialId>,
    pub texture: Option<TextureId>,
    pub command_count: usize,
}

/// Accumulates damaged rectangles for the next frame.
#[derive(Clone, Debug, Default)]
pub struct DamageTracker {
    regions: Vec<Rect>,
    full: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Damage {
    pub full: bool,
    pub regions: Vec<Rect>,
}

impl DamageTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a damage region. Empty and non-finite rectangles are ignored.
    pub fn add(&mut self, rect: Rect) {
        if !rect.is_empty() && rect.is_finite() {
            self.regions.push(rect);
        }
    }

    pub fn add_full(&mut self) {
        self.full = true;
        self.regions.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.full && self.regions.is_empty()
    }

    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.full
    }

    /// Drains accumulated damage.
    pub fn take(&mut self) -> Damage {
        Damage {
            full: std::mem::take(&mut self.full),
            regions: std::mem::take(&mut self.regions),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Color, ColorError, Damage, DamageTracker, DrawCommand, EXECUTION_MODEL_FRAGMENT,
        EXECUTION_MODEL_VERTEX, MaterialError, MaterialId, MaterialRegistry, Scene, SpirvError,
        SpirvModule, Topology, Vertex,
    };
    use ouroboroswm_core::{Point, Rect};

    fn push_instruction(words: &mut Vec<u32>, opcode: u32, operands: &[u32]) {
        let word_count = u32::try_from(operands.len() + 1).unwrap();
        words.push((word_count << 16) | opcode);
        words.extend_from_slice(operands);
    }

    fn string_words(value: &str) -> Vec<u32> {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        let (chunks, _) = bytes.as_chunks::<4>();
        chunks
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect()
    }

    fn entry_point(model: u32, id: u32, name: &str, interface: &[u32]) -> Vec<u32> {
        let mut operands = vec![model, id];
        operands.extend(string_words(name));
        operands.extend_from_slice(interface);
        operands
    }

    fn module_with(entries: &[(u32, u32, &str, &[u32])]) -> SpirvModule {
        let mut words = vec![0x0723_0203, 0x0001_0000, 0, 100, 0];
        for (model, id, name, interface) in entries {
            let operands = entry_point(*model, *id, name, interface);
            push_instruction(&mut words, 15, &operands);
        }
        SpirvModule::from_words(&words).unwrap()
    }

    #[test]
    fn parses_entry_points_and_interfaces() {
        let module = module_with(&[
            (EXECUTION_MODEL_VERTEX, 1, "vs_main", &[2, 3]),
            (EXECUTION_MODEL_FRAGMENT, 2, "fs_main", &[4]),
        ]);
        assert_eq!(module.bound(), 100);
        assert_eq!(module.entry_points().len(), 2);
        assert_eq!(module.entry_point("vs_main").unwrap().id, 1);
        assert_eq!(module.entry_point("vs_main").unwrap().interface, vec![2, 3]);
        assert_eq!(
            module.entry_point("fs_main").unwrap().execution_model,
            EXECUTION_MODEL_FRAGMENT
        );
        assert!(module.has_entry_point("fs_main"));
        assert!(!module.has_entry_point("missing"));
    }

    #[test]
    fn rejects_bad_headers() {
        assert!(matches!(
            SpirvModule::from_bytes(&[0, 1]),
            Err(SpirvError::NotWordAligned(2))
        ));
        assert!(matches!(
            SpirvModule::from_words(&[0x0723_0203, 0, 0, 1, 0]),
            Err(SpirvError::TooShort) | Err(SpirvError::UnsupportedVersion(_))
        ));
        assert!(matches!(
            SpirvModule::from_words(&[0, 0x0001_0000, 0, 1, 0]),
            Err(SpirvError::InvalidMagic(0))
        ));
        assert!(matches!(
            SpirvModule::from_words(&[0x0723_0203, 0x0002_0000, 0, 1, 0]),
            Err(SpirvError::UnsupportedVersion(_))
        ));
        assert!(matches!(
            SpirvModule::from_words(&[0x0723_0203, 0x0001_0000, 0, 0, 0]),
            Err(SpirvError::InvalidBound(0))
        ));
    }

    #[test]
    fn rejects_truncated_and_zero_length_instructions() {
        let mut words = vec![0x0723_0203, 0x0001_0000, 0, 10, 0];
        words.push((5 << 16) | 15); // claims 5 words, provides 1
        assert!(matches!(
            SpirvModule::from_words(&words),
            Err(SpirvError::TruncatedInstruction(5))
        ));

        let mut words = vec![0x0723_0203, 0x0001_0000, 0, 10, 0];
        words.push(15); // zero word count
        assert!(matches!(
            SpirvModule::from_words(&words),
            Err(SpirvError::InvalidInstruction(5))
        ));
    }

    #[test]
    fn rejects_out_of_bounds_entry_point_id() {
        let mut words = vec![0x0723_0203, 0x0001_0000, 0, 10, 0];
        push_instruction(&mut words, 15, &[EXECUTION_MODEL_VERTEX, 11, 0x006e_6961]);
        assert!(matches!(
            SpirvModule::from_words(&words),
            Err(SpirvError::InvalidId { id: 11, bound: 10 })
        ));
    }

    #[test]
    fn material_registry_validates_entries() {
        let module = module_with(&[
            (EXECUTION_MODEL_VERTEX, 1, "vs_main", &[]),
            (EXECUTION_MODEL_FRAGMENT, 2, "fs_main", &[]),
        ]);
        let mut registry = MaterialRegistry::new();
        let id = registry
            .register(module.clone(), "vs_main", "fs_main")
            .unwrap();
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.get(id).unwrap().topology(), Topology::TriangleList);

        assert_eq!(
            registry.register(module.clone(), "missing", "fs_main"),
            Err(MaterialError::MissingEntryPoint("missing".into()))
        );
        assert_eq!(
            registry.register(module.clone(), "fs_main", "vs_main"),
            Err(MaterialError::WrongExecutionModel {
                name: "fs_main".into(),
                expected: EXECUTION_MODEL_VERTEX,
                actual: EXECUTION_MODEL_FRAGMENT,
            })
        );
        assert!(matches!(
            registry.get(MaterialId::from_raw(99)),
            Err(MaterialError::NotFound(id)) if id == MaterialId::from_raw(99)
        ));
        assert!(registry.remove(id).is_ok());
        assert!(registry.is_empty());
    }

    #[test]
    fn color_parsing() {
        assert_eq!(
            Color::from_hex("#ff8000").unwrap(),
            Color::from_rgba8(255, 128, 0, 255)
        );
        assert_eq!(
            Color::from_hex("ff800080").unwrap(),
            Color::from_rgba8(255, 128, 0, 128)
        );
        assert_eq!(Color::from_hex("#12345"), Err(ColorError::InvalidLength(5)));
        assert_eq!(Color::from_hex("#gg0000"), Err(ColorError::InvalidDigit));
    }

    #[test]
    fn scene_sorts_stably_and_batches() {
        let material_a = MaterialId::from_raw(1);
        let material_b = MaterialId::from_raw(2);
        let mut scene = Scene::new();
        scene.push(DrawCommand::Quad {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color: Color::WHITE,
            material: material_a,
            z: 2,
        });
        scene.push(DrawCommand::Quad {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color: Color::WHITE,
            material: material_b,
            z: 1,
        });
        scene.push(DrawCommand::Text {
            origin: Point::new(1.0, 2.0),
            text: "hi".into(),
            size: 12.0,
            color: Color::WHITE,
            material: material_a,
            z: 2,
        });

        let sorted = scene.sorted();
        assert_eq!(sorted[0].material(), Some(material_b));
        assert_eq!(sorted[1].material(), Some(material_a));
        assert_eq!(sorted[2].material(), Some(material_a));

        let batches = scene.batches();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].material, Some(material_b));
        assert_eq!(batches[0].texture, None);
        assert_eq!(batches[0].command_count, 1);
        assert_eq!(batches[1].material, Some(material_a));
        assert_eq!(batches[1].command_count, 2);
    }

    #[test]
    fn scene_supports_custom_geometry() {
        let material = MaterialId::from_raw(7);
        let command = DrawCommand::Custom {
            vertices: vec![Vertex {
                position: [0.0, 0.0],
                uv: [0.0, 0.0],
                color: [1.0; 4],
            }],
            indices: vec![0],
            material,
            z: 0,
        };
        let mut scene = Scene::new();
        scene.push(command);
        assert_eq!(scene.len(), 1);
        assert_eq!(scene.commands()[0].material(), Some(material));
    }

    #[test]
    fn damage_tracker_drains_and_handles_full_repaint() {
        let mut damage = DamageTracker::new();
        assert!(damage.is_empty());
        damage.add(Rect::new(0.0, 0.0, 0.0, 10.0));
        damage.add(Rect::new(f32::NAN, 0.0, 10.0, 10.0));
        assert!(damage.is_empty());

        damage.add(Rect::new(1.0, 2.0, 3.0, 4.0));
        assert_eq!(
            damage.take(),
            Damage {
                full: false,
                regions: vec![Rect::new(1.0, 2.0, 3.0, 4.0)]
            }
        );
        assert!(damage.is_empty());

        damage.add(Rect::new(1.0, 2.0, 3.0, 4.0));
        damage.add_full();
        assert!(damage.is_full());
        assert_eq!(
            damage.take(),
            Damage {
                full: true,
                regions: Vec::new()
            }
        );
    }

    #[test]
    fn scene_translation_moves_every_geometry_kind_and_keeps_z() {
        let material = MaterialId::from_raw(3);
        let texture = crate::TextureId::from_raw(7);
        let mut scene = Scene::new();
        scene.push(DrawCommand::Quad {
            rect: Rect::new(10.0, 20.0, 30.0, 40.0),
            color: Color::WHITE,
            material,
            z: 2,
        });
        scene.push(DrawCommand::Texture {
            source: None,
            rect: Rect::new(5.0, 6.0, 7.0, 8.0),
            texture,
            tint: Color::BLACK,
            z: 1,
        });
        scene.push(DrawCommand::Text {
            origin: Point::new(100.0, 200.0),
            text: "hi".into(),
            size: 16.0,
            color: Color::WHITE,
            material,
            z: 3,
        });
        scene.push(DrawCommand::Custom {
            vertices: vec![Vertex {
                position: [1.0, 2.0],
                uv: [0.5, 0.5],
                color: [1.0, 0.0, 0.0, 1.0],
            }],
            indices: vec![0],
            material,
            z: 4,
        });

        let shifted = scene.translated(-100.0, 20.0);
        assert_eq!(shifted.len(), 4);
        assert_eq!(
            shifted.commands()[0],
            DrawCommand::Quad {
                rect: Rect::new(-90.0, 40.0, 30.0, 40.0),
                color: Color::WHITE,
                material,
                z: 2,
            }
        );
        assert_eq!(
            shifted.commands()[1],
            DrawCommand::Texture {
                source: None,
                rect: Rect::new(-95.0, 26.0, 7.0, 8.0),
                texture,
                tint: Color::BLACK,
                z: 1,
            }
        );
        assert_eq!(
            shifted.commands()[2],
            DrawCommand::Text {
                origin: Point::new(0.0, 220.0),
                text: "hi".into(),
                size: 16.0,
                color: Color::WHITE,
                material,
                z: 3,
            }
        );
        let DrawCommand::Custom {
            vertices,
            indices,
            material: custom_material,
            z,
        } = &shifted.commands()[3]
        else {
            panic!("expected a custom command");
        };
        assert_eq!(vertices[0].position, [-99.0, 22.0]);
        assert_eq!(vertices[0].uv, [0.5, 0.5]);
        assert_eq!(indices, &vec![0]);
        assert_eq!(*custom_material, material);
        assert_eq!(*z, 4);

        // Translation is a pure copy: the original scene is untouched.
        assert_eq!(
            scene.commands()[0],
            DrawCommand::Quad {
                rect: Rect::new(10.0, 20.0, 30.0, 40.0),
                color: Color::WHITE,
                material,
                z: 2,
            }
        );
    }

    #[test]
    fn scene_scaling_maps_logical_geometry_to_physical_pixels() {
        let material = MaterialId::from_raw(3);
        let texture = crate::TextureId::from_raw(7);
        let mut scene = Scene::new();
        scene.push(DrawCommand::Quad {
            rect: Rect::new(10.0, 20.0, 30.0, 40.0),
            color: Color::WHITE,
            material,
            z: 2,
        });
        scene.push(DrawCommand::Texture {
            source: None,
            rect: Rect::new(5.0, 6.0, 7.0, 8.0),
            texture,
            tint: Color::BLACK,
            z: 1,
        });
        scene.push(DrawCommand::Text {
            origin: Point::new(100.0, 200.0),
            text: "hi".into(),
            size: 16.0,
            color: Color::WHITE,
            material,
            z: 3,
        });

        let scaled = scene.scaled(1.5);
        assert_eq!(scaled.len(), 3);
        assert_eq!(
            scaled.commands()[0],
            DrawCommand::Quad {
                rect: Rect::new(15.0, 30.0, 45.0, 60.0),
                color: Color::WHITE,
                material,
                z: 2,
            }
        );
        assert_eq!(
            scaled.commands()[1],
            DrawCommand::Texture {
                source: None,
                rect: Rect::new(7.5, 9.0, 10.5, 12.0),
                texture,
                tint: Color::BLACK,
                z: 1,
            }
        );
        assert_eq!(
            scaled.commands()[2],
            DrawCommand::Text {
                origin: Point::new(150.0, 300.0),
                text: "hi".into(),
                size: 24.0,
                color: Color::WHITE,
                material,
                z: 3,
            }
        );
        assert!(scene.scaled(0.0).is_empty());
        assert!(scene.scaled(f32::NAN).is_empty());
        // Scaling is a pure copy.
        assert_eq!(
            scene.commands()[0],
            DrawCommand::Quad {
                rect: Rect::new(10.0, 20.0, 30.0, 40.0),
                color: Color::WHITE,
                material,
                z: 2,
            }
        );
    }
}
