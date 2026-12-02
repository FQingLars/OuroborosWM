//! Real DRM/KMS output frontend.
//!
//! The backend crate owns DRM master acquisition, KMS snapshots/restoration,
//! `VK_KHR_display` acquisition and libinput. This module is the composition
//! root: it feeds the same `Protocol`/`Workspace`/`SceneRenderer` pipeline used
//! by the windowed backend and presents through the same Vulkan `Swapchain`.
//! There is no GLES/EGL fallback; if Vulkan display is unavailable, startup
//! fails with an actionable error.

use std::collections::BTreeMap;
use std::error::Error;
use std::io;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ouroboroswm_backend_drm::login::LoginSession;
use ouroboroswm_backend_drm::vulkan;
use ouroboroswm_backend_drm::{
    ConnectorCandidate, DrmSession, GestureKind, GesturePhase, InputEvent, LibinputPump,
    ModeCandidate, SelectedOutput, SessionBackend,
};
use ouroboroswm_core::Rect;
use ouroboroswm_renderer::{SceneRenderer, Swapchain, VulkanContext};
use ouroboroswm_ui::{GestureInput, GestureKind as UiGestureKind, GesturePhase as UiGesturePhase};
use smithay::backend::session::Event as SessionEvent;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::reexports::calloop::EventLoop;
use udev::{EventType, MonitorSocket};

use crate::compositor::{OutputInfo, Protocol, global_bounds, left_to_right_positions};
use crate::presenter::{Presenter, present_scene};
use crate::settings::ConfigInput;
use crate::workspace::DesktopConfig;

const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// Upper bound while a frame is due or an animation is running.
const ACTIVE_WAIT: Duration = FRAME_INTERVAL;
/// Upper bound on a completely idle desktop. Poll still wakes immediately on
/// input, Wayland/X11 traffic, udev and session events; this only paces the
/// config mtime check and autosave debounce.
const IDLE_WAIT: Duration = Duration::from_millis(250);
const RESUME_INTERVAL: Duration = Duration::from_millis(500);
const HOTPLUG_INTERVAL: Duration = Duration::from_secs(1);

/// udev monitor for connector changes. Polling remains as a fallback when the
/// kernel/udev socket is unavailable.
fn create_hotplug_monitor() -> Option<MonitorSocket> {
    match udev::MonitorBuilder::new()
        .and_then(|builder| builder.match_subsystem("drm"))
        .and_then(|builder| builder.listen())
    {
        Ok(monitor) => Some(monitor),
        Err(error) => {
            eprintln!("cannot watch DRM hotplug events, falling back to polling: {error}");
            None
        }
    }
}

pub fn run(desktop: &DesktopConfig, config: &ConfigInput) -> Result<(), Box<dyn Error>> {
    let seat = std::env::var("XDG_SEAT").unwrap_or_else(|_| "seat0".to_owned());
    let direct = std::env::var_os("OUROBOROSWM_DRM_DIRECT").is_some_and(|value| value != "0");
    let (session_backend, session_loop) = if direct {
        (SessionBackend::direct(), None)
    } else {
        let (session, notifier) = LibSeatSession::new().map_err(|error| {
            io::Error::other(format!(
                "cannot open a libseat session ({error}). Start seatd or logind and ensure \
                 XDG_RUNTIME_DIR is set, or set OUROBOROSWM_DRM_DIRECT=1 for a direct TTY run"
            ))
        })?;
        let event_loop = EventLoop::<Vec<SessionEvent>>::try_new()?;
        event_loop
            .handle()
            .insert_source(notifier, |event, (), events| events.push(event))?;
        (SessionBackend::libseat(session), Some(event_loop))
    };
    let session = if session_backend.is_libseat() {
        DrmSession::open_with_session(&seat, session_backend.clone())?
    } else {
        DrmSession::open(&seat)?
    };
    if let Err(error) = session.clear_cursor() {
        eprintln!("cannot clear the inherited DRM cursor: {error}");
    }
    if let Err(error) = session.blank_outputs() {
        eprintln!("cannot blank the inherited DRM framebuffer: {error}");
    }
    let selected = session.select_outputs()?;
    let connectors: Vec<ConnectorCandidate> = selected
        .iter()
        .map(|output| output.connector.clone())
        .collect();
    let requested_modes: Vec<ModeCandidate> = selected.iter().map(|output| output.mode).collect();

    let extensions = vulkan::required_instance_extensions();
    let (entry, instance) = VulkanContext::create_instance(&extensions).map_err(|error| {
        std::io::Error::other(format!(
            "Vulkan-native DRM output is unavailable: {error}. --drm requires \
             VK_KHR_display + VK_EXT_acquire_drm_display; there is no GLES/EGL fallback"
        ))
    })?;
    let requests: Vec<vulkan::AcquireRequest<'_>> = connectors
        .iter()
        .zip(&requested_modes)
        .map(|(connector, mode)| vulkan::AcquireRequest { connector, mode })
        .collect();
    let targets = vulkan::acquire_displays(&entry, &instance, session.card(), &requests)?;
    if !vulkan::same_physical_device(&targets) {
        return Err(io::Error::other(
            "DRM outputs map to different Vulkan physical devices; multi-GPU output is not \
             supported, connect every output to one GPU",
        )
        .into());
    }
    let first = targets
        .first()
        .ok_or_else(|| io::Error::other("no DRM display target was acquired"))?;
    let surface = first.create_surface(&entry, &instance)?;
    let context = VulkanContext::from_instance_on_device(
        entry,
        instance,
        first.physical_device,
        Some(surface),
    )?;
    // The renderer, swapchains and display surfaces must outlive each other for
    // the whole process. This is the same single-context leak the winit backend
    // uses; VT resume recreates only surfaces/swapchains, never this context.
    let context: &'static VulkanContext = Box::leak(Box::new(context));

    // One global desktop: outputs are viewports arranged left-to-right in the
    // deterministic selection order. Lua still owns all window placement.
    let (positions, _, bounds) = layout_outputs(&targets, &desktop.output_scales, desktop.scale);
    let mut desktop = desktop.clone();
    desktop.width = bounds.width;
    desktop.height = bounds.height;

    let outputs = output_infos(
        &connectors,
        &requested_modes,
        &targets,
        &positions,
        &desktop.output_scales,
        desktop.scale,
    );
    // Output frontends must copy client shm buffers into textures.
    let mut protocol = Protocol::new_configured_multi(
        &desktop,
        true,
        &outputs,
        config.source.clone(),
        &config.paths,
        config.overrides.clone(),
    )?;

    let summary = protocol
        .outputs()
        .iter()
        .map(|entry| {
            format!(
                "{} ({}x{}@{:.3} Hz at {}, {})",
                entry.output.name(),
                entry.info.width,
                entry.info.height,
                f64::from(entry.info.refresh) / 1000.0,
                entry.info.position.0,
                entry.info.position.1,
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    println!(
        "OuroborosWM DRM — {} on {} ({}x{} global) — WAYLAND_DISPLAY={}",
        summary,
        session.device_path().display(),
        desktop.width,
        desktop.height,
        protocol.socket_name(),
    );
    if let Err(error) = protocol.start_xwayland() {
        eprintln!("XWayland unavailable, continuing without X11 support: {error}");
    }

    let gpu = Gpu::new(context, &targets)?;
    let input = LibinputPump::new_with_session(&seat, session_backend)?;

    let terminate = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&terminate))?;
    }

    let mut presenter = Presenter::default();
    presenter.set_cursor_visible(true);

    let app = DrmApp {
        desktop,
        protocol,
        connectors,
        requested_modes,
        context,
        targets,
        gpu: Some(gpu),
        presenter,
        input,
        login: LoginSession::current(),
        session,
        session_loop,
        terminate,
        paused: false,
        displays_acquired: true,
        last_present: Instant::now(),
        last_resume: Instant::now(),
        last_hotplug: Instant::now(),
        udev_monitor: create_hotplug_monitor(),
    };
    app.run()
}

/// All swapchains plus the one scene renderer shared by every output.
struct Gpu {
    swapchains: Vec<Swapchain<'static>>,
    renderer: SceneRenderer<'static>,
}

impl Gpu {
    fn new(
        context: &'static VulkanContext,
        targets: &[vulkan::DisplayTarget],
    ) -> Result<Self, Box<dyn Error>> {
        let mut swapchains = Vec::with_capacity(targets.len());
        let mut format = None;
        for target in targets {
            let surface = target.create_surface(context.entry(), context.instance())?;
            let swapchain =
                match Swapchain::new(context, surface, target.mode.width, target.mode.height) {
                    Ok(swapchain) => swapchain,
                    Err(error) => {
                        vulkan::destroy_surface(context.entry(), context.instance(), surface);
                        return Err(error.into());
                    }
                };
            match format {
                Some(expected) if swapchain.format() != expected => {
                    return Err(io::Error::other(format!(
                        "all DRM outputs must share one Vulkan format; `{}` reports {:?}, \
                         expected {:?}",
                        target.connector_name,
                        swapchain.format(),
                        expected,
                    ))
                    .into());
                }
                None => format = Some(swapchain.format()),
                _ => {}
            }
            swapchains.push(swapchain);
        }
        let format = format.ok_or_else(|| io::Error::other("no DRM output was acquired"))?;
        let renderer = SceneRenderer::new(context, format)?;
        Ok(Self {
            swapchains,
            renderer,
        })
    }
}

/// Left-to-right viewport geometry for every acquired display.
fn layout_outputs(
    targets: &[vulkan::DisplayTarget],
    scales: &BTreeMap<String, f64>,
    fallback: f64,
) -> (Vec<(i32, i32)>, Vec<Rect>, Rect) {
    let sizes: Vec<(i32, i32)> = targets
        .iter()
        .map(|target| {
            let scale = output_scale(&target.connector_name, scales, fallback);
            (
                (f64::from(target.mode.width) / scale).round() as i32,
                (f64::from(target.mode.height) / scale).round() as i32,
            )
        })
        .collect();
    let positions = left_to_right_positions(&sizes);
    let rects: Vec<Rect> = sizes
        .iter()
        .zip(&positions)
        .map(|((width, height), position)| {
            Rect::new(
                position.0 as f32,
                position.1 as f32,
                *width as f32,
                *height as f32,
            )
        })
        .collect();
    let bounds = global_bounds(&rects);
    (positions, rects, bounds)
}

fn output_infos(
    connectors: &[ConnectorCandidate],
    modes: &[ModeCandidate],
    targets: &[vulkan::DisplayTarget],
    positions: &[(i32, i32)],
    scales: &BTreeMap<String, f64>,
    fallback: f64,
) -> Vec<OutputInfo> {
    connectors
        .iter()
        .zip(modes)
        .zip(targets)
        .zip(positions)
        .map(|(((connector, _), target), position)| OutputInfo {
            name: connector.name.clone(),
            make: "OuroborosWM".to_owned(),
            model: connector.name.clone(),
            physical_size: connector.size_mm.map_or((0, 0), |(width, height)| {
                (
                    i32::try_from(width).unwrap_or(i32::MAX),
                    i32::try_from(height).unwrap_or(i32::MAX),
                )
            }),
            position: *position,
            width: target.mode.width as i32,
            height: target.mode.height as i32,
            scale: output_scale(&connector.name, scales, fallback),
            refresh: i32::try_from(target.mode.refresh_mhz).unwrap_or(60_000),
        })
        .collect()
}

fn output_scale(name: &str, scales: &BTreeMap<String, f64>, fallback: f64) -> f64 {
    scales.get(name).copied().unwrap_or(fallback)
}

/// Maps the backend gesture vocabulary onto the Lua-facing `ui` type.
///
/// The two enums are deliberately separate: `backend-drm` must not depend on
/// the Lua bridge just to describe libinput.
#[allow(clippy::too_many_arguments)]
fn gesture_input(
    kind: GestureKind,
    phase: GesturePhase,
    fingers: u32,
    dx: f64,
    dy: f64,
    scale: f64,
    rotation: f64,
    cancelled: bool,
) -> GestureInput {
    GestureInput {
        kind: match kind {
            GestureKind::Swipe => UiGestureKind::Swipe,
            GestureKind::Pinch => UiGestureKind::Pinch,
            GestureKind::Hold => UiGestureKind::Hold,
        },
        phase: match phase {
            GesturePhase::Begin => UiGesturePhase::Begin,
            GesturePhase::Update => UiGesturePhase::Update,
            GesturePhase::End => UiGesturePhase::End,
        },
        fingers,
        dx,
        dy,
        scale,
        rotation,
        cancelled,
    }
}

/// True when connector names or selected timings differ from the active set.
fn outputs_changed(
    connectors: &[ConnectorCandidate],
    modes: &[ModeCandidate],
    selected: &[SelectedOutput],
) -> bool {
    connectors.len() != selected.len()
        || modes.len() != selected.len()
        || connectors.iter().zip(selected).any(|(connector, output)| {
            connector.connector_id != output.connector.connector_id
                || connector.name != output.connector.name
        })
        || modes
            .iter()
            .zip(selected)
            .any(|(mode, output)| !mode.same_timing(&output.mode))
}

struct DrmApp {
    desktop: DesktopConfig,
    protocol: Protocol,
    connectors: Vec<ConnectorCandidate>,
    requested_modes: Vec<ModeCandidate>,
    context: &'static VulkanContext,
    targets: Vec<vulkan::DisplayTarget>,
    gpu: Option<Gpu>,
    presenter: Presenter,
    input: LibinputPump,
    login: Option<LoginSession>,
    terminate: Arc<AtomicBool>,
    paused: bool,
    displays_acquired: bool,
    last_present: Instant,
    last_resume: Instant,
    last_hotplug: Instant,
    udev_monitor: Option<MonitorSocket>,
    /// Declared before `session_loop` so device fds close while the libseat
    /// notifier (which owns the seat) is still alive.
    session: DrmSession,
    /// libseat event source; `None` in direct mode.
    session_loop: Option<EventLoop<'static, Vec<SessionEvent>>>,
}

impl DrmApp {
    fn run(mut self) -> Result<(), Box<dyn Error>> {
        while !self.terminate.load(Ordering::Relaxed) {
            self.poll_session()?;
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
                // A malformed client request must never tear down the whole
                // VT session. Log and keep serving the remaining clients.
                eprintln!("Wayland dispatch failed: {error}");
            }
            self.protocol.poll_xwayland();

            if self.paused {
                self.try_resume();
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }

            if !self.session_active() {
                self.pause();
                continue;
            }

            self.poll_hotplug();

            let width = self.desktop.width.max(1.0) as u32;
            let height = self.desktop.height.max(1.0) as u32;
            for event in self.input.dispatch(width, height)? {
                self.handle_input(event);
            }
            self.protocol.tick_key_repeat(Instant::now());

            if self.last_present.elapsed() >= FRAME_INTERVAL {
                self.last_present = Instant::now();
                self.present();
            }
            self.wait_for_events();
        }

        self.shutdown();
        Ok(())
    }

    /// Blocks until an input/protocol/session/udev source is ready or the next
    /// animation/timer deadline passes.
    ///
    /// This is what keeps an idle desktop off the CPU. Previously the loop
    /// slept 12 ms even when nothing was happening; now it blocks in `poll(2)`
    /// and wakes immediately on a key, pointer, client commit, X11 event or
    /// hotplug. The timeout only paces scheduled work, with a 250 ms ceiling so
    /// config-file mtime polling and autosave still progress.
    fn wait_for_events(&mut self) {
        let timeout = self.idle_timeout();
        let mut fds = Vec::with_capacity(5);
        fds.push(self.protocol.poll_fd());
        fds.push(self.input.as_fd());
        if let Some(monitor) = &self.udev_monitor {
            fds.push(monitor.as_fd());
        }
        if let Some(session_loop) = &self.session_loop {
            fds.push(session_loop.as_fd());
        }
        if let Some(fd) = self.protocol.xwayland_poll_fd() {
            fds.push(fd);
        }
        if let Err(error) = crate::idle::wait(timeout, &fds) {
            // A bad fd must not kill the session; the next iteration can still
            // make progress, and the error is visible in the log.
            eprintln!("idle poll failed: {error}");
            std::thread::sleep(timeout);
        }
    }

    fn idle_timeout(&mut self) -> Duration {
        if self.presenter.needs_frame(&self.protocol) {
            return ACTIVE_WAIT;
        }
        let now = Instant::now();
        match self.protocol.next_wakeup() {
            Some(due) => due
                .saturating_duration_since(now)
                .max(Duration::from_millis(1))
                .min(IDLE_WAIT),
            None => IDLE_WAIT,
        }
    }

    /// Drains queued udev events. Any add/remove/change under the `drm`
    /// subsystem is worth re-enumerating; duplicate events are harmless because
    /// `poll_hotplug` compares the resulting connector set.
    fn drain_hotplug_events(&self) -> bool {
        let Some(monitor) = &self.udev_monitor else {
            return false;
        };
        let mut relevant = false;
        for event in monitor.iter() {
            if matches!(
                event.event_type(),
                EventType::Add | EventType::Remove | EventType::Change
            ) {
                relevant = true;
            }
        }
        relevant
    }

    /// Re-enumerates connectors when udev reports a DRM change, with a
    /// one-second poll as a fallback. The old GPU stays alive until the new
    /// outputs have been acquired and presented at least once.
    fn poll_hotplug(&mut self) {
        if self.paused {
            return;
        }
        let signaled = self.drain_hotplug_events();
        if !signaled && self.last_hotplug.elapsed() < HOTPLUG_INTERVAL {
            return;
        }
        self.last_hotplug = Instant::now();
        let selected = match self.session.select_outputs() {
            Ok(selected) => selected,
            Err(error) => {
                eprintln!("cannot enumerate DRM outputs: {error}");
                return;
            }
        };
        if !outputs_changed(&self.connectors, &self.requested_modes, &selected) {
            return;
        }
        println!(
            "OuroborosWM DRM — output change detected ({} connected)",
            selected.len()
        );
        if let Err(error) = self.reconfigure_outputs(selected) {
            eprintln!("cannot apply DRM output change, keeping current outputs: {error}");
        }
    }

    fn reconfigure_outputs(&mut self, selected: Vec<SelectedOutput>) -> Result<(), Box<dyn Error>> {
        if selected.is_empty() {
            return Err(io::Error::other("no connected DRM output remains").into());
        }
        let connectors: Vec<ConnectorCandidate> = selected
            .iter()
            .map(|output| output.connector.clone())
            .collect();
        let requested_modes: Vec<ModeCandidate> =
            selected.iter().map(|output| output.mode).collect();
        let requests: Vec<vulkan::AcquireRequest<'_>> = connectors
            .iter()
            .zip(&requested_modes)
            .map(|(connector, mode)| vulkan::AcquireRequest { connector, mode })
            .collect();
        let targets = vulkan::acquire_displays(
            self.context.entry(),
            self.context.instance(),
            self.session.card(),
            &requests,
        )?;
        if !vulkan::same_physical_device(&targets) {
            self.release_targets(&targets);
            return Err(io::Error::other(
                "DRM outputs map to different Vulkan physical devices; multi-GPU output is not \
                 supported",
            )
            .into());
        }
        let gpu = match Gpu::new(self.context, &targets) {
            Ok(gpu) => gpu,
            Err(error) => {
                self.release_targets(&targets);
                return Err(error);
            }
        };
        let (positions, _, bounds) =
            layout_outputs(&targets, &self.desktop.output_scales, self.desktop.scale);
        let outputs = output_infos(
            &connectors,
            &requested_modes,
            &targets,
            &positions,
            &self.desktop.output_scales,
            self.desktop.scale,
        );
        if let Err(error) = self.protocol.replace_outputs(outputs) {
            drop(gpu);
            self.release_targets(&targets);
            return Err(error);
        }

        let old_gpu = self.gpu.take();
        let old_targets = std::mem::replace(&mut self.targets, targets);
        // The new `Gpu` owns a fresh renderer: every old TextureId/MaterialId is
        // invalid and must be recreated before the next frame.
        self.presenter
            .on_renderer_recreated(&mut self.protocol.state.workspace);
        self.gpu = Some(gpu);
        self.connectors = connectors;
        self.requested_modes = requested_modes;
        self.desktop.width = bounds.width;
        self.desktop.height = bounds.height;
        self.presenter.invalidate_full();
        self.last_present = Instant::now() - FRAME_INTERVAL;
        drop(old_gpu);
        self.release_targets(&old_targets);
        let summary = self
            .connectors
            .iter()
            .map(|connector| connector.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "OuroborosWM DRM — outputs now {} ({}x{} global)",
            summary, self.desktop.width, self.desktop.height
        );
        Ok(())
    }

    fn session_active(&self) -> bool {
        if self.session.is_managed() {
            self.session.is_active()
        } else {
            self.login.as_ref().is_none_or(LoginSession::is_active)
        }
    }

    /// Drains libseat enable/disable events. They are what trigger VT
    /// pause/resume; polling `is_active` alone is not enough because libseat
    /// must acknowledge the seat event.
    fn poll_session(&mut self) -> Result<(), Box<dyn Error>> {
        let mut events = Vec::new();
        if let Some(event_loop) = self.session_loop.as_mut() {
            event_loop.dispatch(Duration::ZERO, &mut events)?;
        }
        for event in events {
            match event {
                SessionEvent::PauseSession => {
                    println!("OuroborosWM DRM — session paused");
                    self.pause();
                }
                SessionEvent::ActivateSession => {
                    println!("OuroborosWM DRM — session activated");
                    self.last_resume = Instant::now() - RESUME_INTERVAL;
                    self.try_resume();
                }
            }
        }
        Ok(())
    }

    fn handle_input(&mut self, event: InputEvent) {
        match event {
            InputEvent::Key { keycode, pressed } => self.protocol.key(keycode, pressed),
            InputEvent::Motion { dx, dy } => {
                let scale = self.desktop.scale.max(f64::EPSILON);
                let (x, y) = self.protocol.state.cursor;
                let (x, y) = self.clamp_cursor(x + dx / scale, y + dy / scale);
                self.protocol.pointer_motion(x, y);
            }
            InputEvent::MotionAbsolute { x, y } => {
                let (x, y) = self.clamp_cursor(x, y);
                self.protocol.pointer_motion(x, y);
            }
            InputEvent::Button { code, pressed } => {
                self.protocol.pointer_button(code, pressed);
            }
            InputEvent::Axis {
                horizontal,
                vertical,
            } => self.protocol.pointer_axis(horizontal, vertical),
            InputEvent::TouchDown { slot, x, y } => {
                let (x, y) = self.clamp_cursor(x, y);
                self.protocol.touch_down(slot, x, y);
            }
            InputEvent::TouchMotion { slot, x, y } => {
                let (x, y) = self.clamp_cursor(x, y);
                self.protocol.touch_motion(slot, x, y);
            }
            InputEvent::TouchUp { slot } => self.protocol.touch_up(slot),
            InputEvent::TouchCancel => self.protocol.touch_cancel(),
            InputEvent::TouchFrame => self.protocol.touch_frame(),
            InputEvent::Gesture {
                kind,
                phase,
                fingers,
                dx,
                dy,
                scale,
                rotation,
                cancelled,
                time_usec,
            } => {
                let gesture =
                    gesture_input(kind, phase, fingers, dx, dy, scale, rotation, cancelled);
                self.protocol.pointer_gesture(gesture, time_usec);
            }
            InputEvent::TabletDeviceAdded(tablet) => {
                self.protocol.tablet_device_added(tablet);
            }
            InputEvent::TabletDeviceRemoved(tablet) => {
                self.protocol.tablet_device_removed(tablet);
            }
            InputEvent::TabletProximity {
                tablet,
                tool,
                state,
                x,
                y,
                axes,
            } => {
                let (x, y) = self.clamp_cursor(x, y);
                self.protocol
                    .tablet_proximity(tablet, tool, state, x, y, axes);
            }
            InputEvent::TabletAxis { tool, x, y, axes } => {
                let (x, y) = self.clamp_cursor(x, y);
                self.protocol.tablet_axis(tool, x, y, axes);
            }
            InputEvent::TabletTip { tool, state, x, y } => {
                let (x, y) = self.clamp_cursor(x, y);
                self.protocol.tablet_tip(tool, state, x, y);
            }
            InputEvent::TabletButton {
                tool,
                button,
                pressed,
            } => self.protocol.tablet_button(tool, button, pressed),
            InputEvent::TabletFrame(tool) => self.protocol.tablet_frame(&tool),
        }
    }

    fn clamp_cursor(&self, x: f64, y: f64) -> (f64, f64) {
        let max_x = f64::from((self.desktop.width - 1.0).max(0.0));
        let max_y = f64::from((self.desktop.height - 1.0).max(0.0));
        (x.clamp(0.0, max_x), y.clamp(0.0, max_y))
    }

    fn present(&mut self) {
        let result = {
            let DrmApp {
                gpu,
                presenter,
                protocol,
                desktop,
                ..
            } = self;
            let Some(gpu) = gpu.as_mut() else {
                return;
            };
            match presenter.prepare(&mut gpu.renderer, protocol, desktop) {
                Ok(Some(frame)) => present_scene(
                    &mut gpu.swapchains,
                    &gpu.renderer,
                    protocol,
                    &frame.scene,
                    &frame.outputs,
                    &frame.damage,
                    frame.full,
                ),
                Ok(None) => Ok(()),
                Err(error) => {
                    eprintln!("cannot build DRM scene: {error}");
                    return;
                }
            }
        };
        if let Err(error) = result {
            let failure = crate::recovery::vulkan_failure(&error);
            match crate::recovery::vulkan_disposition(&error) {
                crate::recovery::Disposition::Shutdown => {
                    eprintln!(
                        "fatal DRM presentation failure ({:?}): {}",
                        failure.scope, failure.message
                    );
                    self.terminate.store(true, Ordering::Relaxed);
                }
                crate::recovery::Disposition::Recover => {
                    eprintln!(
                        "DRM presentation failed, rebuilding outputs ({:?}): {}",
                        failure.scope, failure.message
                    );
                    self.pause();
                }
            }
            return;
        }

        // Screencopy shares the presented scene and texture map. Render after
        // KMS presentation so a capture never delays the visible frame.
        let DrmApp {
            gpu,
            presenter,
            protocol,
            desktop,
            context,
            ..
        } = self;
        if let Some(gpu) = gpu.as_mut() {
            presenter.capture_pending(context, &mut gpu.renderer, protocol, desktop);
        }
    }

    /// Stops presentation while the session is inactive. KMS is left to the
    /// VT that took over; the pre-compositor snapshot is restored only on a
    /// normal, active-session shutdown.
    fn pause(&mut self) {
        if self.paused {
            return;
        }
        self.paused = true;
        self.gpu = None;
        // The renderer (and every TextureId/MaterialId) is gone; handles must be
        // recreated in the renderer built on resume.
        self.presenter
            .on_renderer_recreated(&mut self.protocol.state.workspace);
        self.input.suspend();
        self.release_displays();
        self.session.suspend();
    }

    fn try_resume(&mut self) {
        if !self.paused || !self.session_active() || self.last_resume.elapsed() < RESUME_INTERVAL {
            return;
        }
        self.last_resume = Instant::now();
        // A monitor may have been plugged while the VT was inactive; refresh
        // the connector list before acquiring displays again.
        if let Ok(selected) = self.session.select_outputs()
            && outputs_changed(&self.connectors, &self.requested_modes, &selected)
        {
            self.connectors = selected
                .iter()
                .map(|output| output.connector.clone())
                .collect();
            self.requested_modes = selected.iter().map(|output| output.mode).collect();
        }
        match self.resume() {
            Ok(()) => {
                self.last_present = Instant::now();
                let outputs = self
                    .connectors
                    .iter()
                    .map(|connector| connector.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("OuroborosWM DRM — session resumed on {outputs}");
            }
            Err(error) => eprintln!("cannot resume DRM output: {error}"),
        }
    }

    fn resume(&mut self) -> Result<(), Box<dyn Error>> {
        self.session.acquire_master()?;
        if let Err(error) = self.session.clear_cursor() {
            eprintln!("cannot clear the inherited DRM cursor: {error}");
        }
        if let Err(error) = self.session.blank_outputs() {
            eprintln!("cannot blank the inherited DRM framebuffer: {error}");
        }
        let requests: Vec<vulkan::AcquireRequest<'_>> = self
            .connectors
            .iter()
            .zip(&self.requested_modes)
            .map(|(connector, mode)| vulkan::AcquireRequest { connector, mode })
            .collect();
        let targets = match vulkan::acquire_displays(
            self.context.entry(),
            self.context.instance(),
            self.session.card(),
            &requests,
        ) {
            Ok(targets) => targets,
            Err(error) => {
                self.session.suspend();
                return Err(error.into());
            }
        };
        if !vulkan::same_physical_device(&targets) {
            self.release_targets(&targets);
            self.session.suspend();
            return Err(io::Error::other(
                "DRM outputs map to different Vulkan physical devices; multi-GPU output is not \
                 supported",
            )
            .into());
        }
        let gpu = match Gpu::new(self.context, &targets) {
            Ok(gpu) => gpu,
            Err(error) => {
                self.release_targets(&targets);
                self.session.suspend();
                return Err(error);
            }
        };
        if let Err(error) = self.input.resume() {
            drop(gpu);
            self.release_targets(&targets);
            self.session.suspend();
            return Err(error.into());
        }
        self.targets = targets;
        self.gpu = Some(gpu);
        self.displays_acquired = true;
        self.paused = false;
        let (positions, _, bounds) = layout_outputs(
            &self.targets,
            &self.desktop.output_scales,
            self.desktop.scale,
        );
        let outputs = output_infos(
            &self.connectors,
            &self.requested_modes,
            &self.targets,
            &positions,
            &self.desktop.output_scales,
            self.desktop.scale,
        );
        if let Err(error) = self.protocol.replace_outputs(outputs) {
            eprintln!("cannot refresh outputs after resume: {error}");
        } else {
            self.desktop.width = bounds.width;
            self.desktop.height = bounds.height;
            self.presenter.invalidate_full();
        }
        Ok(())
    }

    fn release_targets(&self, targets: &[vulkan::DisplayTarget]) {
        for target in targets {
            if let Err(error) =
                target.release_display(self.context.entry(), self.context.instance())
            {
                eprintln!("cannot release DRM display: {error}");
            }
        }
    }

    fn release_displays(&mut self) {
        if !self.displays_acquired {
            return;
        }
        self.displays_acquired = false;
        self.release_targets(&self.targets);
    }

    fn shutdown(&mut self) {
        self.protocol.flush_autosave();
        self.gpu = None;
        self.presenter.clear_textures();
        self.release_displays();
        if let Err(error) = self.session.shutdown() {
            eprintln!("cannot restore DRM state: {error}");
        }
    }
}

impl Drop for DrmApp {
    fn drop(&mut self) {
        // Covers early `?` returns from `run`; all steps are idempotent.
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::{gesture_input, outputs_changed};
    use ouroboroswm_backend_drm::{ConnectorCandidate, ModeCandidate, SelectedOutput};
    use ouroboroswm_ui::{GestureKind, GesturePhase};

    fn connector(id: u32, name: &str) -> ConnectorCandidate {
        ConnectorCandidate {
            connector_id: id,
            name: name.to_owned(),
            internal: false,
            modes: Vec::new(),
            current_mode: None,
            size_mm: None,
        }
    }

    fn mode(width: u16, height: u16, refresh: u32) -> ModeCandidate {
        ModeCandidate {
            width,
            height,
            refresh,
            preferred: false,
        }
    }

    fn selected(id: u32, name: &str, timing: ModeCandidate) -> SelectedOutput {
        SelectedOutput {
            connector: connector(id, name),
            mode: timing,
        }
    }

    #[test]
    fn backend_gestures_keep_fingers_and_payload_across_the_ui_boundary() {
        let gesture = gesture_input(
            super::GestureKind::Pinch,
            super::GesturePhase::Update,
            3,
            4.5,
            -2.0,
            1.25,
            12.0,
            false,
        );
        assert_eq!(gesture.kind, GestureKind::Pinch);
        assert_eq!(gesture.phase, GesturePhase::Update);
        assert_eq!(gesture.fingers, 3);
        assert_eq!(gesture.dx, 4.5);
        assert_eq!(gesture.dy, -2.0);
        assert_eq!(gesture.scale, 1.25);
        assert_eq!(gesture.rotation, 12.0);
        assert!(!gesture.cancelled);

        let cancelled = gesture_input(
            super::GestureKind::Swipe,
            super::GesturePhase::End,
            3,
            0.0,
            0.0,
            1.0,
            0.0,
            true,
        );
        assert_eq!(cancelled.kind, GestureKind::Swipe);
        assert_eq!(cancelled.phase, GesturePhase::End);
        assert!(cancelled.cancelled);
    }

    #[test]
    fn hotplug_detection_compares_connectors_and_timings() {
        let connections = vec![connector(1, "eDP-1")];
        let timings = vec![mode(1920, 1080, 60)];
        let same = vec![selected(1, "eDP-1", mode(1920, 1080, 60))];
        assert!(!outputs_changed(&connections, &timings, &same));

        let added = vec![
            selected(1, "eDP-1", mode(1920, 1080, 60)),
            selected(2, "DP-1", mode(2560, 1440, 60)),
        ];
        assert!(outputs_changed(&connections, &timings, &added));

        let retimed = vec![selected(1, "eDP-1", mode(1920, 1080, 50))];
        assert!(outputs_changed(&connections, &timings, &retimed));

        let renamed = vec![selected(1, "eDP-2", mode(1920, 1080, 60))];
        assert!(outputs_changed(&connections, &timings, &renamed));
    }
}
