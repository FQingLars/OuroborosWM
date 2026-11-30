//! Blocking wait for the direct DRM frontend.
//!
//! The compositor used to poll its protocol, input and session sources in a
//! fixed sleep loop, which kept an idle desktop awake at 80-250 Hz. Those
//! sources all expose file descriptors, so an idle compositor can block in
//! `poll(2)` and wake immediately on input, a Wayland commit, an X11 event, a
//! session switch or a udev hotplug event. The timeout is only the upper bound
//! until the next timer/animation deadline (or a periodic config/autosave
//! check).

use std::io;
use std::os::fd::BorrowedFd;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};

/// Blocks until one of `fds` is readable, or `timeout` elapses.
///
/// A negative timeout is not used: callers always pass a finite bound so the
/// config mtime and autosave debounce keep making progress on a completely
/// idle desktop. Errors are returned to the caller for logging; a failed wait
/// must not stop the compositor.
pub(crate) fn wait(timeout: Duration, fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    let mut poll_fds: Vec<PollFd<'_>> = fds
        .iter()
        .map(|fd| PollFd::new(fd, PollFlags::IN))
        .collect();
    let timeout = Timespec {
        tv_sec: timeout.as_secs().min(i64::MAX as u64) as i64,
        tv_nsec: i64::from(timeout.subsec_nanos()),
    };
    poll(&mut poll_fds, Some(&timeout))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn zero_timeout_returns_without_file_descriptors() {
        wait(Duration::ZERO, &[]).unwrap();
    }

    #[test]
    fn waits_on_a_regular_file_descriptor() {
        let file = std::fs::File::open("/dev/null").unwrap();
        let fd = file.as_fd();
        wait(Duration::from_millis(1), &[fd]).unwrap();
    }
}
