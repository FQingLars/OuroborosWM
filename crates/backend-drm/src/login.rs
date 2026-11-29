//! Optional systemd-logind session probe.
//!
//! A compositor on a VT must not reclaim DRM master while its session is
//! inactive. `libseat` is the usual abstraction, but this backend intentionally
//! keeps a zero-link-dependency path: libsystemd is loaded dynamically, and if
//! it is unavailable the caller treats the session as always active.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int};
use std::fmt;

use libloading::{Library, Symbol};

type SdPidGetSession = unsafe extern "C" fn(c_int, *mut *mut c_char) -> c_int;
type SdSessionIsActive = unsafe extern "C" fn(*const c_char) -> c_int;

/// The logind session containing this process.
pub struct LoginSession {
    _library: Library,
    session: CString,
    is_active: SdSessionIsActive,
}

impl fmt::Debug for LoginSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoginSession")
            .field("session", &self.session)
            .field("active", &self.is_active())
            .finish_non_exhaustive()
    }
}

impl LoginSession {
    /// Finds the logind session for the current process. Returns `None` when
    /// libsystemd or the session information is unavailable (for example on a
    /// bare TTY or a seatd-only system).
    #[must_use]
    pub fn current() -> Option<Self> {
        unsafe {
            let library = Library::new("libsystemd.so.0").ok()?;
            let get_session: Symbol<'_, SdPidGetSession> =
                library.get(b"sd_pid_get_session\0").ok()?;
            let is_active: Symbol<'_, SdSessionIsActive> =
                library.get(b"sd_session_is_active\0").ok()?;

            let mut raw: *mut c_char = std::ptr::null_mut();
            if (get_session)(0, &mut raw) < 0 || raw.is_null() {
                return None;
            }
            let session = CStr::from_ptr(raw).to_owned();
            libc::free(raw.cast());
            let is_active = *is_active;

            Some(Self {
                _library: library,
                session,
                is_active,
            })
        }
    }

    /// Whether the session is currently active (the foreground VT).
    #[must_use]
    pub fn is_active(&self) -> bool {
        unsafe { (self.is_active)(self.session.as_ptr()) > 0 }
    }
}
