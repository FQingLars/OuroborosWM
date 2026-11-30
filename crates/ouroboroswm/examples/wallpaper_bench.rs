//! Offscreen renderer benchmark for the animated wallpaper material.
//!
//! Run with:
//! `cargo run --release -p ouroboroswm --example wallpaper_bench`
//!
//! This isolates the Vulkan path from the host compositor: each iteration
//! renders a full-output quad into an offscreen target, waits for the GPU and
//! reads the pixels back. The readback is identical for every variant, so the
//! difference between solid and sea is the shader cost.

use std::error::Error;
use std::time::{Duration, Instant};

use ouroboroswm_core::Rect;
use ouroboroswm_renderer::{
    Color, DEFAULT_FORMAT, DrawCommand, OffscreenTarget, Scene, SceneRenderer, VulkanContext,
};

const WIDTH: u32 = 2560;
const HEIGHT: u32 = 1600;
const FRAMES: usize = 120;
const WARMUP: usize = 3;

fn main() -> Result<(), Box<dyn Error>> {
    let context = VulkanContext::new()?;
    let mut renderer = SceneRenderer::new(&context, DEFAULT_FORMAT)?;

    let sea = renderer.register_material(
        include_bytes!("../../../assets/shaders/sea.vert.spv"),
        include_bytes!("../../../assets/shaders/sea.frag.spv"),
        "main",
        "main",
    )?;

    let rect = Rect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32);
    let color = Color::new(0.04, 0.11, 0.14, 1.0);

    let mut solid = Scene::new();
    solid.push(DrawCommand::Quad {
        rect,
        color,
        material: renderer.material(),
        z: 0,
    });

    let mut shader = Scene::new();
    shader.push(DrawCommand::ShaderQuad {
        rect,
        color,
        material: sea,
        params: [1.0, 3.4, 0.62, 1.25, 0.18, 0.55, 1.05, 0.0],
        scale: 1.0,
        z: 0,
    });

    let only = std::env::var("BENCH_ONLY").unwrap_or_default();
    if only != "sea" {
        bench("solid quad", &context, &renderer, &solid)?;
    }
    if only != "solid" {
        bench("sea shader", &context, &renderer, &shader)?;
    }
    Ok(())
}

fn bench(
    label: &str,
    context: &VulkanContext,
    renderer: &SceneRenderer<'_>,
    scene: &Scene,
) -> Result<(), Box<dyn Error>> {
    let target = OffscreenTarget::new(context, WIDTH, HEIGHT, DEFAULT_FORMAT)?;
    for _ in 0..WARMUP {
        renderer.render(&target, scene, Color::BLACK)?;
    }

    let mut samples = Vec::with_capacity(FRAMES);
    for _ in 0..FRAMES {
        let started = Instant::now();
        renderer.render(&target, scene, Color::BLACK)?;
        samples.push(started.elapsed());
    }

    let total: Duration = samples.iter().sum();
    let average = total / FRAMES as u32;
    let max = samples.iter().copied().max().unwrap_or_default();
    let min = samples.iter().copied().min().unwrap_or_default();
    println!(
        "{label}: {WIDTH}x{HEIGHT} avg={:.2}ms min={:.2}ms max={:.2}ms -> {:.1} fps",
        average.as_secs_f64() * 1000.0,
        min.as_secs_f64() * 1000.0,
        max.as_secs_f64() * 1000.0,
        1.0 / average.as_secs_f64(),
    );
    Ok(())
}
