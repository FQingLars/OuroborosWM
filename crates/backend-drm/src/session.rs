//! Device-opening backend: direct `open(2)` or a libseat seat.
//!
//! The compositor never opens DRM or input devices directly when libseat is in
//! use. `libseat` owns the fd lifecycle and must see every close so seatd can
//! release the device; closing a borrowed fd ourselves would leak the seat
//! reservation. `SessionBackend::direct` keeps the old root/TTY path available
//! for debugging and for systems without a seat manager.

use std::io;
use std::os::unix::io::OwnedFd;
use std::path::Path;

use rustix::fs::{Mode, OFlags};
use smithay::backend::session::AsErrno;
use smithay::backend::session::Session as SmithaySession;
use smithay::backend::session::libseat::LibSeatSession;

use crate::error::Error;

/// One way of opening privileged devices for the compositor.
#[derive(Clone, Debug)]
pub struct SessionBackend {
    libseat: Option<LibSeatSession>,
}

impl SessionBackend {
    /// Direct `open(2)` without a session manager.
    #[must_use]
    pub const fn direct() -> Self {
        Self { libseat: None }
    }

    /// A libseat session created by the caller. Clones share the same seat.
    #[must_use]
    pub fn libseat(session: LibSeatSession) -> Self {
        Self {
            libseat: Some(session),
        }
    }

    /// Whether this backend is managed by libseat.
    #[must_use]
    pub const fn is_libseat(&self) -> bool {
        self.libseat.is_some()
    }

    /// Opens `path` through the session. Every fd opened here must be closed
    /// through [`Self::close`], including in `Drop` implementations.
    pub fn open(&mut self, path: &Path, flags: OFlags) -> Result<OwnedFd, Error> {
        if let Some(session) = self.libseat.as_mut() {
            session.open(path, flags).map_err(|error| {
                let errno = error.as_errno().unwrap_or(libc::EIO);
                Error::Open {
                    path: path.to_path_buf(),
                    source: io::Error::from_raw_os_error(errno),
                }
            })
        } else {
            rustix::fs::open(path, flags | OFlags::CLOEXEC, Mode::empty()).map_err(|error| {
                Error::Open {
                    path: path.to_path_buf(),
                    source: error.into(),
                }
            })
        }
    }

    /// Closes a device fd. libseat errors are logged rather than returned: the
    /// fd is closed by drop either way, and shutdown must not abort on a seat
    /// manager that already disappeared.
    pub fn close(&mut self, fd: OwnedFd) {
        if let Some(session) = self.libseat.as_mut()
            && let Err(error) = session.close(fd)
        {
            eprintln!("ouroboroswm: cannot close device through libseat: {error}");
        }
    }

    /// The session is active when libseat says so; direct sessions are always
    /// considered active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.libseat.as_ref().is_none_or(SmithaySession::is_active)
    }

    /// Seat name reported by the session.
    #[must_use]
    pub fn seat(&self) -> String {
        self.libseat
            .as_ref()
            .map_or_else(|| "seat0".to_owned(), SmithaySession::seat)
    }

    /// Requests a virtual-terminal switch.
    pub fn change_vt(&mut self, vt: i32) -> Result<(), Error> {
        if let Some(session) = self.libseat.as_mut() {
            session.change_vt(vt).map_err(|error| Error::Session {
                operation: "change VT",
                detail: error.to_string(),
            })
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SessionBackend;
    use rustix::fs::OFlags;

    #[test]
    fn direct_backend_is_active_and_reports_a_seat() {
        let backend = SessionBackend::direct();
        assert!(!backend.is_libseat());
        assert!(backend.is_active());
        assert_eq!(backend.seat(), "seat0");
    }

    #[test]
    fn direct_backend_opens_and_closes_a_device() {
        let mut backend = SessionBackend::direct();
        let fd = backend
            .open(std::path::Path::new("/dev/null"), OFlags::RDWR)
            .expect("open /dev/null");
        backend.close(fd);
    }
}
