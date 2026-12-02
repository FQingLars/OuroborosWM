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
use std::mem::MaybeUninit;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, epoll, poll};

/// Blocks until one of `fds` becomes ready, or `timeout` elapses.
///
/// Returns `true` when at least one descriptor reported an event, `false` on a
/// clean timeout. A negative timeout is not used: callers always pass a finite
/// bound so the config mtime and autosave debounce keep making progress on a
/// completely idle desktop. Errors are returned to the caller for logging; a
/// failed wait must not stop the compositor.
pub(crate) fn wait(timeout: Duration, fds: &[BorrowedFd<'_>]) -> io::Result<bool> {
    let mut poll_fds: Vec<PollFd<'_>> = fds
        .iter()
        .map(|fd| PollFd::new(fd, PollFlags::IN))
        .collect();
    let timeout = Timespec {
        tv_sec: timeout.as_secs().min(i64::MAX as u64) as i64,
        tv_nsec: i64::from(timeout.subsec_nanos()),
    };
    match poll(&mut poll_fds, Some(&timeout)) {
        Ok(_) => {}
        // A signal (SIGTERM/SIGHUP on shutdown) is not a failed wait. Return
        // without sleeping so the caller can observe its terminate flag.
        Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    Ok(poll_fds.iter().any(|fd| !fd.revents().is_empty()))
}

/// Edge-triggered waiter for the winit fd proxy.
///
/// A level-triggered poll would immediately wake again while a descriptor stays
/// readable, flooding the event loop. Edge-triggered epoll only reports a
/// transition, so one wake is delivered per batch of data; the winit loop
/// drains the source before the next edge can arrive. Register descriptors once
/// and reuse the waiter: re-adding an already-readable fd produces a new edge.
pub(crate) struct EdgeWaiter {
    epoll: OwnedFd,
    events: [MaybeUninit<epoll::Event>; 8],
}

impl EdgeWaiter {
    pub(crate) fn new(fds: &[BorrowedFd<'_>]) -> io::Result<Self> {
        let epoll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        for (index, fd) in fds.iter().enumerate() {
            epoll::add(
                &epoll,
                fd,
                epoll::EventData::new_u64(index as u64),
                epoll::EventFlags::IN
                    | epoll::EventFlags::ERR
                    | epoll::EventFlags::HUP
                    | epoll::EventFlags::ET,
            )?;
        }
        Ok(Self {
            epoll,
            events: std::array::from_fn(|_| MaybeUninit::uninit()),
        })
    }

    /// Blocks until an edge arrives or `timeout` elapses.
    pub(crate) fn wait(&mut self, timeout: Duration) -> io::Result<bool> {
        let timeout = Timespec {
            tv_sec: timeout.as_secs().min(i64::MAX as u64) as i64,
            tv_nsec: i64::from(timeout.subsec_nanos()),
        };
        let (events, _) = epoll::wait(&self.epoll, &mut self.events, Some(&timeout))?;
        Ok(!events.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn zero_timeout_returns_without_file_descriptors() {
        assert!(!wait(Duration::ZERO, &[]).unwrap());
    }

    #[test]
    fn waits_on_a_regular_file_descriptor() {
        let file = std::fs::File::open("/dev/null").unwrap();
        let fd = file.as_fd();
        assert!(wait(Duration::from_millis(1), &[fd]).unwrap());
    }

    #[test]
    fn edge_waits_only_once_per_new_data() {
        let (mut writer, reader) = UnixStream::pair().unwrap();
        let mut waiter = EdgeWaiter::new(&[reader.as_fd()]).unwrap();
        assert!(!waiter.wait(Duration::ZERO).unwrap());

        writer.write_all(b"x").unwrap();
        assert!(waiter.wait(Duration::from_millis(50)).unwrap());
        // Still readable, but no new edge until the writer sends more data.
        assert!(!waiter.wait(Duration::ZERO).unwrap());

        writer.write_all(b"y").unwrap();
        assert!(waiter.wait(Duration::from_millis(50)).unwrap());
    }
}
