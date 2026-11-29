//! DRM/KMS device access, output discovery and state restoration.
//!
//! `--drm` takes DRM master directly. We snapshot the CRTC/connector setup
//! before Vulkan programs the output and restore it in `Drop`, so a normal exit
//! (or SIGINT/SIGTERM handled by the caller) leaves the previous mode intact.

use std::ffi::OsStr;
use std::io;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use drm::Device as BasicDevice;
use drm::control::{
    Device as ControlDevice, Mode, connector, crtc, encoder, framebuffer, property,
};
use rustix::fs::OFlags;

use crate::error::Error;
use crate::output::{self, ConnectorCandidate, ModeCandidate, SelectedOutput};
use crate::session::SessionBackend;

fn drm_error(operation: &'static str, source: io::Error) -> Error {
    Error::Drm { operation, source }
}

/// An open DRM card node that can issue KMS ioctls.
#[derive(Debug)]
pub struct Card {
    path: PathBuf,
    fd: Option<OwnedFd>,
    session: Option<SessionBackend>,
}

impl Card {
    /// Opens `path` read/write and close-on-exec without a session manager.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, Error> {
        Self::open_with_session(path, &SessionBackend::direct())
    }

    /// Opens `path` through `session`. The fd is closed through the same
    /// session in `Drop`, which is what lets seatd release the device.
    pub fn open_with_session(
        path: impl Into<PathBuf>,
        session: &SessionBackend,
    ) -> Result<Self, Error> {
        let path = path.into();
        let mut session = session.clone();
        let fd = session.open(&path, OFlags::RDWR | OFlags::CLOEXEC)?;
        Ok(Self {
            path,
            fd: Some(fd),
            session: Some(session),
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Raw fd for Vulkan's `vkGetDrmDisplayEXT` / `vkAcquireDrmDisplayEXT`.
    #[must_use]
    pub fn raw_fd(&self) -> RawFd {
        self.fd
            .as_ref()
            .expect("Card fd is present until Drop")
            .as_raw_fd()
    }

    /// Takes DRM master. This is the point where a running compositor on the
    /// same seat is detected. `EINVAL` means this fd is already master, which
    /// seatd/logind may have arranged before handing it over.
    pub fn acquire_master(&self) -> Result<(), Error> {
        match self.acquire_master_lock() {
            Ok(()) => Ok(()),
            Err(source) if source.raw_os_error() == Some(libc::EINVAL) => Ok(()),
            Err(source) => Err(Error::Master {
                path: self.path.clone(),
                source,
            }),
        }
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        if let (Some(fd), Some(mut session)) = (self.fd.take(), self.session.take()) {
            session.close(fd);
        }
    }
}

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd
            .as_ref()
            .expect("Card fd is present until Drop")
            .as_fd()
    }
}

impl BasicDevice for Card {}

impl ControlDevice for Card {}

/// A CRTC captured before Vulkan takes over the output.
#[derive(Clone, Debug)]
pub struct CrtcSnapshot {
    pub handle: crtc::Handle,
    pub mode: Option<Mode>,
    pub framebuffer: Option<framebuffer::Handle>,
    pub position: (u32, u32),
}

/// One mutable connector property worth restoring (currently `DPMS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectorProperty {
    pub property: property::Handle,
    pub value: property::RawValue,
}

/// The connector-to-CRTC mapping captured before Vulkan takes over.
#[derive(Clone, Debug)]
pub struct ConnectorSnapshot {
    pub handle: connector::Handle,
    pub crtc: Option<crtc::Handle>,
    pub dpms: Option<ConnectorProperty>,
}

/// The full KMS state needed to restore the display on exit.
#[derive(Clone, Debug, Default)]
pub struct SavedState {
    pub crtcs: Vec<CrtcSnapshot>,
    pub connectors: Vec<ConnectorSnapshot>,
}

/// One CRTC restore step derived from [`SavedState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreAction {
    pub crtc: crtc::Handle,
    /// `true` restores the captured mode/framebuffer, `false` disables the CRTC.
    pub enable: bool,
    pub connectors: Vec<connector::Handle>,
}

impl SavedState {
    /// Builds the restore plan. Every CRTC known at startup gets an action, so
    /// a CRTC that Vulkan enabled from an inactive state is explicitly
    /// disabled again.
    #[must_use]
    pub fn plan(&self) -> Vec<RestoreAction> {
        let crtcs: Vec<(u32, bool)> = self
            .crtcs
            .iter()
            .map(|snapshot| {
                (
                    u32::from(snapshot.handle),
                    snapshot.mode.is_some() && snapshot.framebuffer.is_some(),
                )
            })
            .collect();
        let connectors: Vec<(u32, Option<u32>)> = self
            .connectors
            .iter()
            .map(|snapshot| (u32::from(snapshot.handle), snapshot.crtc.map(u32::from)))
            .collect();
        plan_from_facts(&self.crtcs, &crtcs, &connectors)
            .into_iter()
            .map(|(crtc_id, enable, connector_ids)| RestoreAction {
                crtc: raw_handle(crtc_id),
                enable,
                connectors: connector_ids.into_iter().map(raw_handle).collect(),
            })
            .collect()
    }

    /// Restores every CRTC from the snapshot. Continues after individual
    /// failures so one bad CRTC does not prevent the others from recovering.
    pub fn restore(&self, card: &Card) -> Result<(), Error> {
        let mut first_error = None;
        for action in self.plan() {
            let result = if action.enable {
                let snapshot = self
                    .crtcs
                    .iter()
                    .find(|snapshot| snapshot.handle == action.crtc)
                    .expect("restore plan is built from the saved CRTC list");
                card.set_crtc(
                    snapshot.handle,
                    snapshot.framebuffer,
                    snapshot.position,
                    &action.connectors,
                    snapshot.mode,
                )
            } else {
                card.set_crtc(action.crtc, None, (0, 0), &[], None)
            };
            if let Err(source) = result {
                let error = Error::Restore {
                    crtc: u32::from(action.crtc),
                    source,
                };
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        for connector in &self.connectors {
            if let Some(dpms) = connector.dpms
                && let Err(source) = card.set_property(connector.handle, dpms.property, dpms.value)
                && first_error.is_none()
            {
                first_error = Some(Error::RestoreConnector {
                    connector: u32::from(connector.handle),
                    source,
                });
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

/// Pure grouping logic, kept separate so the restore plan is testable without
/// constructing `drm::control::Mode` values or a device.
fn plan_from_facts(
    crtcs: &[CrtcSnapshot],
    facts: &[(u32, bool)],
    connectors: &[(u32, Option<u32>)],
) -> Vec<(u32, bool, Vec<u32>)> {
    let mut plan: Vec<(u32, bool, Vec<u32>)> = crtcs
        .iter()
        .zip(facts)
        .map(|(snapshot, (crtc_id, enable))| {
            let attached = connectors
                .iter()
                .filter_map(|(connector_id, attached_to)| {
                    (*attached_to == Some(*crtc_id)).then_some(*connector_id)
                })
                .collect();
            (u32::from(snapshot.handle), *enable, attached)
        })
        .collect();
    plan.sort_by_key(|(crtc_id, _, _)| *crtc_id);
    plan
}

fn raw_handle<T: From<std::num::NonZeroU32>>(id: u32) -> T {
    T::from(std::num::NonZeroU32::new(id).expect("DRM handles are non-zero"))
}

/// Snapshots the CRTC and connector state before Vulkan programs the output.
pub fn snapshot(card: &Card) -> Result<SavedState, Error> {
    let resources = card
        .resource_handles()
        .map_err(|source| drm_error("get DRM resources", source))?;

    let mut crtcs = Vec::with_capacity(resources.crtcs().len());
    for handle in resources.crtcs() {
        let info = card
            .get_crtc(*handle)
            .map_err(|source| drm_error("get CRTC", source))?;
        crtcs.push(CrtcSnapshot {
            handle: *handle,
            mode: info.mode(),
            framebuffer: info.framebuffer(),
            position: info.position(),
        });
    }

    let mut connectors = Vec::with_capacity(resources.connectors().len());
    for handle in resources.connectors() {
        let info = card
            .get_connector(*handle, false)
            .map_err(|source| drm_error("get connector", source))?;
        connectors.push(ConnectorSnapshot {
            handle: *handle,
            crtc: current_crtc(card, &info),
            dpms: dpms_property(card, *handle),
        });
    }

    Ok(SavedState { crtcs, connectors })
}

fn dpms_property(card: &Card, handle: connector::Handle) -> Option<ConnectorProperty> {
    let properties = card.get_properties(handle).ok()?;
    properties.iter().find_map(|(property, value)| {
        let info = card.get_property(*property).ok()?;
        (info.name() == c"DPMS").then_some(ConnectorProperty {
            property: *property,
            value: *value,
        })
    })
}

fn current_crtc(card: &Card, info: &connector::Info) -> Option<crtc::Handle> {
    let encoder = info.current_encoder()?;
    encoder_crtc(card, encoder)
}

fn encoder_crtc(card: &Card, encoder: encoder::Handle) -> Option<crtc::Handle> {
    card.get_encoder(encoder).ok().and_then(|info| info.crtc())
}

/// Lists connected connectors with their advertised modes.
pub fn connected_connectors(card: &Card) -> Result<Vec<ConnectorCandidate>, Error> {
    let resources = card
        .resource_handles()
        .map_err(|source| drm_error("get DRM resources", source))?;
    let mut candidates = Vec::new();
    for handle in resources.connectors() {
        let info = card
            .get_connector(*handle, true)
            .map_err(|source| drm_error("probe connector", source))?;
        if info.state() != connector::State::Connected || info.modes().is_empty() {
            continue;
        }
        let modes: Vec<ModeCandidate> = info.modes().iter().map(ModeCandidate::from_drm).collect();
        let current_mode = current_crtc(card, &info)
            .and_then(|crtc| card.get_crtc(crtc).ok())
            .and_then(|crtc| crtc.mode())
            .map(|mode| ModeCandidate::from_drm(&mode));
        candidates.push(ConnectorCandidate {
            connector_id: u32::from(*handle),
            name: format!("{}-{}", info.interface().as_str(), info.interface_id()),
            internal: is_internal(info.interface()),
            modes,
            current_mode,
            size_mm: info.size(),
        });
    }
    Ok(candidates)
}

fn is_internal(interface: connector::Interface) -> bool {
    matches!(
        interface,
        connector::Interface::EmbeddedDisplayPort
            | connector::Interface::LVDS
            | connector::Interface::DSI
            | connector::Interface::DPI
    )
}

/// The udev-selected DRM card that currently holds DRM master.
#[derive(Debug)]
pub struct DrmSession {
    /// `None` while a libseat session is paused: the device is closed so
    /// seatd/logind can hand it to the VT that took over.
    card: Option<Card>,
    path: PathBuf,
    saved: SavedState,
    session: SessionBackend,
    managed: bool,
    master: bool,
}

impl DrmSession {
    /// Opens the primary GPU for `seat` with direct `open(2)`, takes DRM master
    /// and snapshots KMS. Used only for the explicit direct fallback.
    pub fn open(seat: &str) -> Result<Self, Error> {
        let path = primary_gpu(seat)?;
        Self::open_device(path)
    }

    /// Opens the primary GPU for `seat` through libseat. libseat is responsible
    /// for making the device usable; the compositor still takes DRM master on
    /// the resulting fd because it is the process driving the CRTCs.
    pub fn open_with_session(seat: &str, session: SessionBackend) -> Result<Self, Error> {
        let path = primary_gpu(seat)?;
        Self::open_device_with_session(path, session)
    }

    /// Opens an explicit DRM device path with direct `open(2)`. Exposed for
    /// testing error paths and for `OUROBOROSWM_DRM_DEVICE` overrides.
    pub fn open_device(path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        let card = Card::open(&path)?;
        card.acquire_master()?;
        let saved = match snapshot(&card) {
            Ok(saved) => saved,
            Err(error) => {
                let _ = card.release_master_lock();
                return Err(error);
            }
        };
        Ok(Self {
            card: Some(card),
            path,
            saved,
            session: SessionBackend::direct(),
            managed: false,
            master: true,
        })
    }

    /// Opens an explicit DRM device path through a libseat session.
    pub fn open_device_with_session(
        path: impl Into<PathBuf>,
        session: SessionBackend,
    ) -> Result<Self, Error> {
        let path = path.into();
        let card = Card::open_with_session(&path, &session)?;
        let saved = snapshot(&card)?;
        Ok(Self {
            card: Some(card),
            path,
            saved,
            session,
            managed: true,
            master: true,
        })
    }

    #[must_use]
    pub fn card(&self) -> &Card {
        self.card
            .as_ref()
            .expect("DRM card is open while the session is active")
    }

    #[must_use]
    pub fn device_path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn saved(&self) -> &SavedState {
        &self.saved
    }

    /// Clears any cursor plane left enabled by the previous DRM master.
    ///
    /// The greeter may hand over the card with its own hardware cursor still
    /// programmed; our compositor draws a software cursor, so leaving that
    /// plane alone shows two pointers.
    #[allow(deprecated)]
    pub fn clear_cursor(&self) -> Result<(), Error> {
        let card = self.card();
        for crtc in &self.saved.crtcs {
            card.set_cursor(crtc.handle, None::<&drm::control::dumbbuffer::DumbBuffer>)
                .map_err(|source| drm_error("clear cursor", source))?;
        }
        Ok(())
    }

    /// Disables inherited CRTCs so the greeter's framebuffer cannot remain
    /// visible underneath the Vulkan display plane.
    ///
    /// Taking DRM master does not clear the previous mode; without an explicit
    /// blank the login manager's primary plane can keep scanning out while our
    /// overlay/display plane appears above it.
    #[allow(deprecated)]
    pub fn blank_outputs(&self) -> Result<(), Error> {
        let card = self.card();
        for crtc in &self.saved.crtcs {
            card.set_crtc(crtc.handle, None, (0, 0), &[], None)
                .map_err(|source| drm_error("blank CRTC", source))?;
        }
        Ok(())
    }

    #[must_use]
    pub const fn holds_master(&self) -> bool {
        self.master
    }

    /// Chooses the connector and mode that `--drm` will drive.
    pub fn select_output(&self) -> Result<SelectedOutput, Error> {
        let connectors = connected_connectors(self.card())?;
        output::select_output(&connectors)
    }

    /// Selects every connected output with a usable mode, in stable order.
    pub fn select_outputs(&self) -> Result<Vec<SelectedOutput>, Error> {
        let connectors = connected_connectors(self.card())?;
        output::select_outputs(&connectors)
    }

    /// Reopens the card after a pause. libseat hands out a master-capable fd
    /// while the seat is active, so unlike the direct path this must not issue
    /// `drmSetMaster`: the seat provider already owns the master handoff.
    pub fn acquire_master(&mut self) -> Result<(), Error> {
        if self.master {
            return Ok(());
        }
        if self.card.is_none() {
            self.card = Some(Card::open_with_session(&self.path, &self.session)?);
        }
        if !self.managed {
            self.card().acquire_master()?;
        }
        self.master = true;
        Ok(())
    }

    /// Drops DRM master while the session is inactive. With libseat the card
    /// itself is closed so seatd/logind can revoke it completely; it is
    /// reopened in [`Self::acquire_master`] on activation.
    pub fn suspend(&mut self) {
        if !self.master {
            return;
        }
        if self.managed {
            // Dropping the `Card` closes the fd through `SessionBackend`,
            // which is what releases the device reservation in seatd/logind.
            self.card = None;
            self.master = false;
            return;
        }
        if let Some(card) = self.card.as_ref() {
            let _ = card.release_master_lock();
        }
        self.master = false;
    }

    /// Restores the pre-compositor KMS state and releases DRM master. Safe to
    /// call more than once. With libseat, closing the card through the session
    /// releases the device after restore.
    pub fn shutdown(&mut self) -> Result<(), Error> {
        if !self.master {
            return Ok(());
        }
        let Some(card) = self.card.as_ref() else {
            self.master = false;
            return Ok(());
        };
        let restored = self.saved.restore(card);
        let released = if self.managed {
            Ok(())
        } else {
            card.release_master_lock().map_err(|source| Error::Drm {
                operation: "release DRM master",
                source,
            })
        };
        self.master = false;
        restored.and(released)
    }

    /// Whether the underlying seat is currently active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.session.is_active()
    }

    /// Whether this session is managed by libseat.
    #[must_use]
    pub const fn is_managed(&self) -> bool {
        self.managed
    }
}

impl Drop for DrmSession {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            eprintln!("ouroboroswm: cannot restore DRM state on exit: {error}");
        }
    }
}

/// Picks the primary GPU for the seat with udev, preferring the boot VGA
/// device, then the first card in lexical order.
fn primary_gpu(seat: &str) -> Result<PathBuf, Error> {
    if let Ok(path) = std::env::var("OUROBOROSWM_DRM_DEVICE") {
        return Ok(PathBuf::from(path));
    }

    let mut enumerator = udev::Enumerator::new().map_err(Error::Udev)?;
    enumerator.match_subsystem("drm").map_err(Error::Udev)?;
    enumerator
        .match_sysname("card[0-9]*")
        .map_err(Error::Udev)?;
    let seat = OsStr::new(seat);

    let mut gpus: Vec<(bool, PathBuf)> = enumerator
        .scan_devices()
        .map_err(Error::Udev)?
        .filter(|device| {
            device
                .property_value("ID_SEAT")
                .is_none_or(|device_seat| device_seat == seat)
        })
        .filter_map(|device| {
            let path = device.devnode().map(Path::to_path_buf)?;
            Some((is_boot_vga(&device), path))
        })
        .collect();
    gpus.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    gpus.into_iter()
        .next()
        .map(|(_, path)| path)
        .ok_or_else(|| Error::NoGpu {
            seat: seat.to_string_lossy().into_owned(),
        })
}

fn is_boot_vga(device: &udev::Device) -> bool {
    device
        .parent_with_subsystem(Path::new("pci"))
        .ok()
        .flatten()
        .and_then(|parent| parent.attribute_value("boot_vga").map(ToOwned::to_owned))
        .is_some_and(|value| value == "1")
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use drm::control::{connector, crtc};

    use super::{CrtcSnapshot, SavedState, plan_from_facts, raw_handle};

    fn crtc_handle(id: u32) -> crtc::Handle {
        crtc::Handle::from(NonZeroU32::new(id).unwrap())
    }

    fn connector_handle(id: u32) -> connector::Handle {
        connector::Handle::from(NonZeroU32::new(id).unwrap())
    }

    #[test]
    fn restore_plan_groups_connectors_and_disables_inactive_crtcs() {
        let crtcs = [
            CrtcSnapshot {
                handle: crtc_handle(10),
                mode: None,
                framebuffer: None,
                position: (0, 0),
            },
            CrtcSnapshot {
                handle: crtc_handle(20),
                mode: None,
                framebuffer: None,
                position: (0, 0),
            },
        ];
        let facts = [(10, false), (20, true)];
        let connectors = [
            (101, Some(10)),
            (102, Some(20)),
            (103, Some(20)),
            (104, None),
        ];

        let plan = plan_from_facts(&crtcs, &facts, &connectors);
        assert_eq!(
            plan,
            vec![(10, false, vec![101]), (20, true, vec![102, 103]),]
        );
    }

    #[test]
    fn saved_state_plan_covers_every_crtc_in_handle_order() {
        let state = SavedState {
            crtcs: vec![
                CrtcSnapshot {
                    handle: crtc_handle(30),
                    mode: None,
                    framebuffer: None,
                    position: (0, 0),
                },
                CrtcSnapshot {
                    handle: crtc_handle(10),
                    mode: None,
                    framebuffer: None,
                    position: (0, 0),
                },
            ],
            connectors: vec![
                super::ConnectorSnapshot {
                    handle: connector_handle(2),
                    crtc: Some(crtc_handle(30)),
                    dpms: None,
                },
                super::ConnectorSnapshot {
                    handle: connector_handle(1),
                    crtc: None,
                    dpms: None,
                },
            ],
        };
        let plan = state.plan();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].crtc, crtc_handle(10));
        assert!(!plan[0].enable);
        assert!(plan[0].connectors.is_empty());
        assert_eq!(plan[1].crtc, crtc_handle(30));
        assert_eq!(plan[1].connectors, vec![connector_handle(2)]);
    }

    #[test]
    fn raw_handle_round_trips_nonzero_ids() {
        assert_eq!(u32::from(raw_handle::<crtc::Handle>(42)), 42);
    }

    #[test]
    fn missing_device_is_reported_as_an_open_error() {
        let error = super::DrmSession::open_device("/dev/ouroboroswm-no-such-drm");
        assert!(matches!(error, Err(super::Error::Open { .. })));
    }
}
