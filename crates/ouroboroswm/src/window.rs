//! Nested winit window with Vulkan presentation.
//!
//! The compositor still runs its own Wayland socket; client shm frames are
//! uploaded as textures and the shared scene is presented to a normal window.
//! This is the development output backend, not a DRM session.

use std::error::Error;
use std::time::{Duration, Instant};

use ouroboroswm_renderer::{SceneRenderer, Swapchain, VulkanContext, VulkanError, swapchain};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::compositor::Protocol;
use crate::presenter::{Presenter, present_scene};
use crate::settings::ConfigInput;
use crate::workspace::DesktopConfig;

pub fn run(desktop: &DesktopConfig, config: &ConfigInput) -> Result<(), Box<dyn Error>> {
    let event_loop = EventLoop::new()?;
    let mut protocol = Protocol::new_configured(
        desktop,
        true,
        None,
        config.source.clone(),
        &config.paths,
        config.overrides.clone(),
    )?;
    println!(
        "OuroborosWM windowed — WAYLAND_DISPLAY={}",
        protocol.socket_name()
    );
    if let Err(error) = protocol.start_xwayland() {
        eprintln!("XWayland unavailable, continuing without X11 support: {error}");
    }

    let mut app = App {
        desktop: desktop.clone(),
        protocol,
        window: None,
        gpu: None,
        presenter: Presenter::default(),
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

struct Gpu {
    // The context is leaked so `Swapchain` and `SceneRenderer` can both borrow
    // it while living in the same struct. One context lives for the process.
    context: &'static VulkanContext,
    swapchain: Swapchain<'static>,
    renderer: SceneRenderer<'static>,
}

struct App {
    desktop: DesktopConfig,
    protocol: Protocol,
    window: Option<Window>,
    gpu: Option<Gpu>,
    presenter: Presenter,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("OuroborosWM")
            .with_inner_size(LogicalSize::new(
                f64::from(self.desktop.width),
                f64::from(self.desktop.height),
            ));
        let window = match event_loop.create_window(attributes) {
            Ok(window) => window,
            Err(error) => {
                eprintln!("cannot create window: {error}");
                event_loop.exit();
                return;
            }
        };

        window.set_cursor_visible(false);
        self.protocol.set_output_scale(window.scale_factor());
        match create_gpu(&window) {
            Ok(gpu) => {
                self.window = Some(window);
                self.gpu = Some(gpu);
            }
            Err(error) => {
                eprintln!("cannot create Vulkan swapchain: {error}");
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.protocol.set_output_scale(scale_factor);
                self.presenter.invalidate_full();
            }
            WindowEvent::Resized(size) => {
                if size.width == 0 || size.height == 0 {
                    return;
                }
                let scale = self.window.as_ref().map_or(1.0, Window::scale_factor);
                let logical = size.to_logical::<f32>(scale);
                self.desktop.width = logical.width;
                self.desktop.height = logical.height;
                if let Err(error) = self
                    .protocol
                    .state
                    .workspace
                    .resize(logical.width, logical.height)
                {
                    eprintln!("cannot resize workspace: {error}");
                }
                self.protocol.resize_output(logical.width, logical.height);
                self.protocol.state.cursor.0 = self
                    .protocol
                    .state
                    .cursor
                    .0
                    .clamp(0.0, f64::from((logical.width - 1.0).max(0.0)));
                self.protocol.state.cursor.1 = self
                    .protocol
                    .state
                    .cursor
                    .1
                    .clamp(0.0, f64::from((logical.height - 1.0).max(0.0)));
                if let Some(gpu) = &mut self.gpu
                    && let Err(error) = gpu.swapchain.resize(size.width, size.height)
                {
                    eprintln!("cannot resize swapchain: {error}");
                }
                self.presenter.invalidate_full();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key
                    && let Some(scancode) = map_key(code)
                {
                    self.protocol
                        .key(scancode, event.state == ElementState::Pressed);
                }
            }
            WindowEvent::CursorEntered { .. } => self.presenter.set_cursor_visible(true),
            WindowEvent::CursorLeft { .. } => self.presenter.set_cursor_visible(false),
            WindowEvent::CursorMoved { position, .. } => {
                let scale = self.window.as_ref().map_or(1.0, Window::scale_factor);
                let position = position.to_logical::<f64>(scale);
                self.protocol.pointer_motion(position.x, position.y);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(button) = map_button(button) {
                    self.protocol
                        .pointer_button(button, state == ElementState::Pressed);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (horizontal, vertical) = match delta {
                    MouseScrollDelta::LineDelta(horizontal, vertical) => {
                        (f64::from(horizontal) * 10.0, f64::from(vertical) * 10.0)
                    }
                    MouseScrollDelta::PixelDelta(position) => (position.x, position.y),
                };
                self.protocol.pointer_axis(horizontal, vertical);
            }
            WindowEvent::RedrawRequested => self.redraw(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Wayland/X11 protocol events arrive without a winit event, so wait
        // with a short deadline instead of blocking until the next input. This
        // keeps X11 clients and idle Wayland commits responsive without
        // presenting frames that have no damage.
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(8),
        ));
        if let Err(error) = self.protocol.poll_config() {
            eprintln!("config reload failed: {error}");
        }
        if let Err(error) = self.protocol.state.workspace.autosave_tick() {
            eprintln!("autosave failed: {error}");
        }
        if self.protocol.take_reloaded() {
            self.presenter.clear_textures();
            self.presenter.invalidate_full();
        }
        if let Err(error) = self.protocol.poll() {
            eprintln!("Wayland dispatch failed: {error}");
        }
        self.protocol.poll_xwayland();
        self.protocol.tick_key_repeat(std::time::Instant::now());
        if let Some(window) = &self.window
            && self.presenter.needs_frame(&self.protocol)
        {
            window.request_redraw();
        }
    }
}

impl App {
    fn redraw(&mut self) {
        let App {
            desktop,
            protocol,
            window,
            gpu,
            presenter,
        } = self;
        let (Some(window), Some(gpu)) = (window.as_ref(), gpu.as_mut()) else {
            return;
        };

        let frame = match presenter.prepare(&mut gpu.renderer, protocol, desktop) {
            Ok(frame) => frame,
            Err(error) => {
                eprintln!("cannot build scene: {error}");
                return;
            }
        };
        if let Some(frame) = frame {
            window.pre_present_notify();
            match present_scene(
                std::slice::from_mut(&mut gpu.swapchain),
                &gpu.renderer,
                protocol,
                &frame.scene,
                &frame.outputs,
                &frame.damage,
                frame.full,
            ) {
                Ok(()) => {}
                Err(VulkanError::SwapchainOutOfDate) => {
                    let size = window.inner_size();
                    if size.width > 0 && size.height > 0 {
                        let _ = gpu.swapchain.resize(size.width, size.height);
                    }
                }
                Err(other) => eprintln!("cannot present frame: {other}"),
            }
        }
        // Screencopy renders the same composed scene offscreen; do it after
        // presentation so a client cannot stall the frame being shown. An idle
        // desktop still services queued captures.
        presenter.capture_pending(gpu.context, &mut gpu.renderer, protocol, desktop);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.protocol.flush_autosave();
    }
}

#[allow(unsafe_code)]
fn create_gpu(window: &Window) -> Result<Gpu, Box<dyn Error>> {
    let extensions = swapchain::required_instance_extensions(window)?;
    let (entry, instance) = VulkanContext::create_instance(&extensions)?;
    // SAFETY: the surface is owned by the swapchain and destroyed before the
    // instance (the leaked context lives for the process).
    let surface = unsafe { swapchain::create_surface(&entry, &instance, window)? };
    let context = VulkanContext::from_instance(entry, instance, Some(surface))?;
    let context: &'static VulkanContext = Box::leak(Box::new(context));

    let size = window.inner_size();
    let swapchain = Swapchain::new(context, surface, size.width, size.height)?;
    let renderer = SceneRenderer::new(context, swapchain.format())?;
    Ok(Gpu {
        context,
        swapchain,
        renderer,
    })
}

/// Maps winit physical keys to Linux evdev scancodes (the numbers XKB expects
/// minus 8; Smithay's `Keycode` takes the evdev code directly).
fn map_key(key: KeyCode) -> Option<u32> {
    Some(match key {
        KeyCode::KeyA => 30,
        KeyCode::KeyB => 48,
        KeyCode::KeyC => 46,
        KeyCode::KeyD => 32,
        KeyCode::KeyE => 18,
        KeyCode::KeyF => 33,
        KeyCode::KeyG => 34,
        KeyCode::KeyH => 35,
        KeyCode::KeyI => 23,
        KeyCode::KeyJ => 36,
        KeyCode::KeyK => 37,
        KeyCode::KeyL => 38,
        KeyCode::KeyM => 50,
        KeyCode::KeyN => 49,
        KeyCode::KeyO => 24,
        KeyCode::KeyP => 25,
        KeyCode::KeyQ => 16,
        KeyCode::KeyR => 19,
        KeyCode::KeyS => 31,
        KeyCode::KeyT => 20,
        KeyCode::KeyU => 22,
        KeyCode::KeyV => 47,
        KeyCode::KeyW => 17,
        KeyCode::KeyX => 45,
        KeyCode::KeyY => 21,
        KeyCode::KeyZ => 44,
        KeyCode::Digit1 => 2,
        KeyCode::Digit2 => 3,
        KeyCode::Digit3 => 4,
        KeyCode::Digit4 => 5,
        KeyCode::Digit5 => 6,
        KeyCode::Digit6 => 7,
        KeyCode::Digit7 => 8,
        KeyCode::Digit8 => 9,
        KeyCode::Digit9 => 10,
        KeyCode::Digit0 => 11,
        KeyCode::Escape => 1,
        KeyCode::Tab => 15,
        KeyCode::Enter => 28,
        KeyCode::Space => 57,
        KeyCode::Backspace => 14,
        KeyCode::Delete => 111,
        KeyCode::Insert => 110,
        KeyCode::Home => 102,
        KeyCode::End => 107,
        KeyCode::PageUp => 104,
        KeyCode::PageDown => 109,
        KeyCode::ArrowLeft => 105,
        KeyCode::ArrowRight => 106,
        KeyCode::ArrowUp => 103,
        KeyCode::ArrowDown => 108,
        KeyCode::ShiftLeft => 42,
        KeyCode::ShiftRight => 54,
        KeyCode::ControlLeft => 29,
        KeyCode::ControlRight => 97,
        KeyCode::AltLeft => 56,
        KeyCode::AltRight => 100,
        KeyCode::SuperLeft => 125,
        KeyCode::SuperRight => 126,
        KeyCode::CapsLock => 58,
        KeyCode::Minus => 12,
        KeyCode::Equal => 13,
        KeyCode::BracketLeft => 26,
        KeyCode::BracketRight => 27,
        KeyCode::Backslash => 43,
        KeyCode::Semicolon => 39,
        KeyCode::Quote => 40,
        KeyCode::Backquote => 41,
        KeyCode::Comma => 51,
        KeyCode::Period => 52,
        KeyCode::Slash => 53,
        KeyCode::F1 => 59,
        KeyCode::F2 => 60,
        KeyCode::F3 => 61,
        KeyCode::F4 => 62,
        KeyCode::F5 => 63,
        KeyCode::F6 => 64,
        KeyCode::F7 => 65,
        KeyCode::F8 => 66,
        KeyCode::F9 => 67,
        KeyCode::F10 => 68,
        KeyCode::F11 => 87,
        KeyCode::F12 => 88,
        _ => return None,
    })
}

fn map_button(button: MouseButton) -> Option<u32> {
    Some(match button {
        MouseButton::Left => 0x110,
        MouseButton::Right => 0x111,
        MouseButton::Middle => 0x112,
        MouseButton::Back => 0x113,
        MouseButton::Forward => 0x114,
        MouseButton::Other(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{map_button, map_key};
    use winit::keyboard::KeyCode;

    #[test]
    fn maps_common_physical_keys_to_evdev() {
        assert_eq!(map_key(KeyCode::KeyA), Some(30));
        assert_eq!(map_key(KeyCode::KeyZ), Some(44));
        assert_eq!(map_key(KeyCode::Digit1), Some(2));
        assert_eq!(map_key(KeyCode::Digit0), Some(11));
        assert_eq!(map_key(KeyCode::Escape), Some(1));
        assert_eq!(map_key(KeyCode::Enter), Some(28));
        assert_eq!(map_key(KeyCode::ArrowLeft), Some(105));
        assert_eq!(map_key(KeyCode::F12), Some(88));
        assert_eq!(map_key(KeyCode::ShiftLeft), Some(42));
    }

    #[test]
    fn maps_mouse_buttons_to_linux_codes() {
        assert_eq!(map_button(winit::event::MouseButton::Left), Some(0x110));
        assert_eq!(map_button(winit::event::MouseButton::Right), Some(0x111));
        assert_eq!(map_button(winit::event::MouseButton::Middle), Some(0x112));
        assert_eq!(map_button(winit::event::MouseButton::Other(9)), None);
    }
}
