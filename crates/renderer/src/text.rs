//! Pure-Rust glyph rasterization and a shelf-packed glyph atlas.
//!
//! The font is bundled at compile time, so text rendering never touches system
//! font paths. Glyphs are rasterized on demand, cached by `(character, pixel
//! size)` and packed into one RGBA atlas that is uploaded through the shared
//! textured pipeline.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use ash::vk;
use fontdue::{Font, FontSettings};
use ouroboroswm_core::{Point, Rect};

use crate::vulkan::{PipelineBinding, VulkanContext, VulkanError};
use crate::{TextureId, TextureRenderer};

/// Bundled free font. See `assets/fonts/LICENSE-NotoSans.txt`.
const FONT_BYTES: &[u8] = include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf");

/// Atlas width in texels.
pub(crate) const ATLAS_WIDTH: u32 = 1024;
/// Atlas height in texels.
pub(crate) const ATLAS_HEIGHT: u32 = 1024;

/// One blank texel between packed glyphs keeps nearest-neighbour sampling from
/// bleeding a neighbour into a glyph edge.
const GLYPH_PADDING: u32 = 1;

/// Largest supported glyph size. Bigger requests fail instead of allocating an
/// unbounded atlas row.
const MAX_GLYPH_SIZE: f32 = 512.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GlyphKey {
    character: char,
    pixel_size: u16,
}

/// Rasterized glyph placed in the atlas.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AtlasGlyph {
    uv: [f32; 4],
    width: u32,
    height: u32,
    /// Horizontal offset from the pen position to the bitmap's left edge.
    offset_x: i32,
    /// Vertical offset from the baseline to the bitmap's bottom edge.
    offset_y: i32,
    advance: f32,
}

/// A glyph positioned in scene coordinates with its atlas texture coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlacedGlyph {
    /// Destination rectangle in top-left scene coordinates.
    pub(crate) rect: Rect,
    /// Atlas coordinates as `[u0, v0, u1, v1]`, `v0` at the glyph top.
    pub(crate) uv: [f32; 4],
}

/// Font rasterizer plus CPU-side glyph atlas.
pub(crate) struct GlyphAtlas {
    font: Font,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    glyphs: HashMap<GlyphKey, AtlasGlyph>,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
    dirty: bool,
}

impl GlyphAtlas {
    pub(crate) fn new() -> Result<Self, TextError> {
        let font =
            Font::from_bytes(FONT_BYTES, FontSettings::default()).map_err(TextError::Font)?;
        Ok(Self {
            font,
            width: ATLAS_WIDTH,
            height: ATLAS_HEIGHT,
            pixels: vec![0; (ATLAS_WIDTH * ATLAS_HEIGHT * 4) as usize],
            glyphs: HashMap::new(),
            cursor_x: 0,
            cursor_y: 0,
            row_height: 0,
            dirty: false,
        })
    }

    pub(crate) const fn width(&self) -> u32 {
        self.width
    }

    pub(crate) const fn height(&self) -> u32 {
        self.height
    }

    /// Tightly packed RGBA texels, top row first.
    pub(crate) fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub(crate) const fn dirty(&self) -> bool {
        self.dirty
    }

    pub(crate) fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    #[cfg(test)]
    pub(crate) fn glyph_count(&self) -> usize {
        self.glyphs.len()
    }

    /// Lays out `text` with the top-left corner of the first line box at
    /// `origin`. `\n` starts a new line; other control characters advance like
    /// ordinary glyphs.
    pub(crate) fn layout(
        &mut self,
        origin: Point,
        text: &str,
        size: f32,
    ) -> Result<Vec<PlacedGlyph>, TextError> {
        let pixel_size = quantize(size)?;
        let line = self.line_metrics(pixel_size);
        let mut placed = Vec::with_capacity(text.chars().count());
        let mut pen_x = origin.x;
        let mut line_top = origin.y;

        for character in text.chars() {
            match character {
                '\n' => {
                    pen_x = origin.x;
                    line_top += line.new_line_size;
                }
                '\r' => {}
                _ => {
                    let glyph = self.glyph(character, pixel_size)?;
                    if glyph.width > 0 && glyph.height > 0 {
                        let baseline = line_top + line.ascent;
                        let x = pen_x + glyph.offset_x as f32;
                        let y = baseline - glyph.offset_y as f32 - glyph.height as f32;
                        placed.push(PlacedGlyph {
                            rect: Rect::new(x, y, glyph.width as f32, glyph.height as f32),
                            uv: glyph.uv,
                        });
                    }
                    pen_x += glyph.advance;
                }
            }
        }

        Ok(placed)
    }

    fn line_metrics(&self, pixel_size: u16) -> TextLineMetrics {
        let pixels = f32::from(pixel_size);
        self.font
            .horizontal_line_metrics(pixels)
            .map(|metrics| TextLineMetrics {
                ascent: metrics.ascent,
                new_line_size: metrics.new_line_size,
            })
            .unwrap_or(TextLineMetrics {
                ascent: pixels * 0.8,
                new_line_size: pixels,
            })
    }

    fn glyph(&mut self, character: char, pixel_size: u16) -> Result<AtlasGlyph, TextError> {
        let key = GlyphKey {
            character,
            pixel_size,
        };
        if let Some(glyph) = self.glyphs.get(&key) {
            return Ok(*glyph);
        }

        let (metrics, bitmap) = self.font.rasterize(character, f32::from(pixel_size));
        let width = u32::try_from(metrics.width).map_err(|_| TextError::AtlasFull)?;
        let height = u32::try_from(metrics.height).map_err(|_| TextError::AtlasFull)?;
        let advance = metrics.advance_width;

        if width == 0 || height == 0 {
            let glyph = AtlasGlyph {
                uv: [0.0; 4],
                width,
                height,
                offset_x: metrics.xmin,
                offset_y: metrics.ymin,
                advance,
            };
            self.glyphs.insert(key, glyph);
            return Ok(glyph);
        }

        let (x, y) = self.allocate(width, height)?;
        debug_assert_eq!(bitmap.len(), (width * height) as usize);
        for (row, coverage) in bitmap
            .chunks_exact(width as usize)
            .take(height as usize)
            .enumerate()
        {
            let destination = ((y as usize + row) * self.width as usize + x as usize) * 4;
            for (column, &coverage) in coverage.iter().enumerate() {
                let texel = destination + column * 4;
                self.pixels[texel..texel + 4].copy_from_slice(&[255, 255, 255, coverage]);
            }
        }

        let glyph = AtlasGlyph {
            uv: [
                x as f32 / self.width as f32,
                y as f32 / self.height as f32,
                (x + width) as f32 / self.width as f32,
                (y + height) as f32 / self.height as f32,
            ],
            width,
            height,
            offset_x: metrics.xmin,
            offset_y: metrics.ymin,
            advance,
        };
        self.glyphs.insert(key, glyph);
        self.dirty = true;
        Ok(glyph)
    }

    /// Shelf allocator: fill a row left to right, then start a new row below the
    /// tallest glyph seen in the current row.
    fn allocate(&mut self, width: u32, height: u32) -> Result<(u32, u32), TextError> {
        if width > self.width || height > self.height {
            return Err(TextError::AtlasFull);
        }
        if self.cursor_x.saturating_add(width) > self.width {
            self.cursor_x = 0;
            self.cursor_y = self
                .cursor_y
                .saturating_add(self.row_height + GLYPH_PADDING);
            self.row_height = 0;
        }
        if self.cursor_y.saturating_add(height) > self.height {
            return Err(TextError::AtlasFull);
        }
        let position = (self.cursor_x, self.cursor_y);
        self.cursor_x = self.cursor_x.saturating_add(width + GLYPH_PADDING);
        self.row_height = self.row_height.max(height);
        Ok(position)
    }
}

/// The subset of fontdue's line metrics the layout uses.
#[derive(Clone, Copy, Debug)]
struct TextLineMetrics {
    ascent: f32,
    new_line_size: f32,
}

fn quantize(size: f32) -> Result<u16, TextError> {
    if !size.is_finite() || size < 0.5 || size > MAX_GLYPH_SIZE {
        return Err(TextError::InvalidSize(size));
    }
    let pixels = size.round().clamp(1.0, MAX_GLYPH_SIZE);
    Ok(pixels as u16)
}

/// Errors from atlas construction and glyph layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TextError {
    /// The bundled font could not be parsed.
    Font(&'static str),
    /// Requested pixel size is zero, negative, non-finite or too large.
    InvalidSize(f32),
    /// The atlas page has no room for another glyph.
    AtlasFull,
}

impl From<TextError> for VulkanError {
    fn from(error: TextError) -> Self {
        match error {
            TextError::Font(message) => Self::Font(message),
            TextError::InvalidSize(size) => Self::InvalidTextSize(size),
            TextError::AtlasFull => Self::TextAtlasFull,
        }
    }
}

/// Owns the CPU atlas and the GPU texture it is mirrored into.
///
/// Layout and upload use interior mutability because `SceneRenderer::batches`
/// borrows the renderer immutably on both the offscreen and swapchain paths.
pub(crate) struct TextRenderer<'a> {
    state: Mutex<TextState<'a>>,
}

struct TextState<'a> {
    atlas: GlyphAtlas,
    textures: TextureRenderer<'a>,
    atlas_texture: Option<TextureId>,
}

impl<'a> TextRenderer<'a> {
    pub(crate) fn new(context: &'a VulkanContext, format: vk::Format) -> Result<Self, VulkanError> {
        Ok(Self {
            state: Mutex::new(TextState {
                atlas: GlyphAtlas::new()?,
                textures: TextureRenderer::new(context, format)?,
                atlas_texture: None,
            }),
        })
    }

    pub(crate) fn layout(
        &self,
        origin: Point,
        text: &str,
        size: f32,
    ) -> Result<Vec<PlacedGlyph>, VulkanError> {
        let mut state = self.lock();
        Ok(state.atlas.layout(origin, text, size)?)
    }

    /// Uploads the atlas after new glyphs were rasterized. The previous texture
    /// is released only after the replacement exists, and only between frames
    /// (both render paths fence the previous submission), so no in-flight
    /// descriptor set is invalidated.
    pub(crate) fn sync(&self) -> Result<(), VulkanError> {
        let mut state = self.lock();
        if !state.atlas.dirty() {
            return Ok(());
        }
        let TextState {
            atlas,
            textures,
            atlas_texture,
        } = &mut *state;
        let uploaded = textures.upload(
            atlas.width(),
            atlas.height(),
            vk::Format::R8G8B8A8_UNORM,
            atlas.pixels(),
        )?;
        if let Some(previous) = atlas_texture.replace(uploaded) {
            textures.remove(previous);
        }
        atlas.clear_dirty();
        Ok(())
    }

    /// Descriptor set for the current atlas; `None` before the first glyph.
    pub(crate) fn descriptor_set(&self) -> Result<Option<vk::DescriptorSet>, VulkanError> {
        let state = self.lock();
        match state.atlas_texture {
            Some(texture) => state.textures.descriptor_set(texture).map(Some),
            None => Ok(None),
        }
    }

    pub(crate) fn pipeline(&self) -> PipelineBinding<'a> {
        self.lock().textures.pipeline().binding()
    }

    fn lock(&self) -> MutexGuard<'_, TextState<'a>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::{GlyphAtlas, MAX_GLYPH_SIZE, TextError};
    use ouroboroswm_core::Point;

    #[test]
    fn lays_out_glyphs_with_metrics_and_ascii_advances() {
        let mut atlas = GlyphAtlas::new().unwrap();
        let glyphs = atlas.layout(Point::new(0.0, 0.0), "AV", 24.0).unwrap();
        assert_eq!(glyphs.len(), 2);
        for glyph in &glyphs {
            assert!(glyph.rect.width > 0.0 && glyph.rect.height > 0.0);
            assert!(glyph.rect.is_finite());
            assert!(glyph.uv.iter().all(|value| (0.0..=1.0).contains(value)));
            assert!(glyph.uv[0] < glyph.uv[2]);
            assert!(glyph.uv[1] < glyph.uv[3]);
        }
        assert!(glyphs[1].rect.x > glyphs[0].rect.x);
        assert!(atlas.dirty());
        assert_eq!(atlas.glyph_count(), 2);
    }

    #[test]
    fn caches_glyphs_by_character_and_quantized_pixel_size() {
        let mut atlas = GlyphAtlas::new().unwrap();
        let first = atlas.layout(Point::new(0.0, 0.0), "A", 20.0).unwrap();
        let cached = atlas.layout(Point::new(40.0, 0.0), "A", 20.4).unwrap();
        assert_eq!(atlas.glyph_count(), 1);
        assert_eq!(first[0].uv, cached[0].uv);

        let other_size = atlas.layout(Point::new(0.0, 0.0), "A", 21.0).unwrap();
        assert_eq!(atlas.glyph_count(), 2);
        assert_ne!(first[0].uv, other_size[0].uv);
    }

    #[test]
    fn spaces_advance_without_painting() {
        let mut atlas = GlyphAtlas::new().unwrap();
        let glyphs = atlas.layout(Point::new(0.0, 0.0), "a a", 20.0).unwrap();
        assert_eq!(glyphs.len(), 2);
        assert!(glyphs[1].rect.x > glyphs[0].rect.right());

        let spaces = atlas.layout(Point::new(0.0, 0.0), "   ", 20.0).unwrap();
        assert!(spaces.is_empty());
    }

    #[test]
    fn newline_resets_the_pen_and_moves_down() {
        let mut atlas = GlyphAtlas::new().unwrap();
        let glyphs = atlas.layout(Point::new(5.0, 5.0), "A\nB", 20.0).unwrap();
        assert_eq!(glyphs.len(), 2);
        assert!(glyphs[1].rect.y > glyphs[0].rect.y);
        assert!(glyphs[1].rect.x < glyphs[0].rect.right());
    }

    #[test]
    fn clearing_dirty_tracks_new_glyphs_only() {
        let mut atlas = GlyphAtlas::new().unwrap();
        atlas.layout(Point::new(0.0, 0.0), "A", 20.0).unwrap();
        assert!(atlas.dirty());
        atlas.clear_dirty();
        assert!(!atlas.dirty());

        atlas.layout(Point::new(0.0, 0.0), "A", 20.0).unwrap();
        assert!(!atlas.dirty());
        atlas.layout(Point::new(0.0, 0.0), "B", 20.0).unwrap();
        assert!(atlas.dirty());
    }

    #[test]
    fn rejects_invalid_glyph_sizes() {
        let mut atlas = GlyphAtlas::new().unwrap();
        assert_eq!(
            atlas.layout(Point::new(0.0, 0.0), "x", 0.0),
            Err(TextError::InvalidSize(0.0))
        );
        assert!(matches!(
            atlas.layout(Point::new(0.0, 0.0), "x", f32::NAN),
            Err(TextError::InvalidSize(size)) if size.is_nan()
        ));
        assert!(matches!(
            atlas.layout(Point::new(0.0, 0.0), "x", MAX_GLYPH_SIZE + 1.0),
            Err(TextError::InvalidSize(_))
        ));
    }
}
