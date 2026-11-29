//! Allowlisted session actions requested by Lua with `wm.session`.
//!
//! The configuration can only ask for one of a fixed set of actions; it can
//! never supply an argv, a shell string or a unit name. Requests are queued
//! here (the same way `wm.exec` shares its [`CommandTable`] with the runtime)
//! and drained by the compositor poll loop, which runs them on the compositor
//! thread so no Lua handler blocks the event loop.
//!
//! `logout` deliberately asks the session manager to terminate the login
//! session (`loginctl terminate-session "$XDG_SESSION_ID"`). The compositor
//! then exits through its normal SIGTERM/drop path, so DRM/KMS state is
//! restored. When no session id is available the fallback is a self SIGTERM,
//! not `process::exit`.
//!
//! [`CommandTable`]: crate::CommandTable

use std::cell::RefCell;
use std::rc::Rc;

use crate::behavior::spawn_detached;

/// A fixed session-management action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionAction {
    /// End the login session (graceful compositor shutdown).
    Logout,
    /// Reboot the machine.
    Reboot,
    /// Power the machine off.
    PowerOff,
    /// Suspend the machine.
    Suspend,
}

impl SessionAction {
    /// Every action accepted by `wm.session`, in documentation order.
    pub const ALL: [SessionAction; 4] = [
        SessionAction::Logout,
        SessionAction::Reboot,
        SessionAction::PowerOff,
        SessionAction::Suspend,
    ];

    /// Parses the exact Lua name of an action. Aliases are rejected on
    /// purpose: the allowlist stays small and typo-free.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim() {
            "logout" => Some(SessionAction::Logout),
            "reboot" => Some(SessionAction::Reboot),
            "poweroff" => Some(SessionAction::PowerOff),
            "suspend" => Some(SessionAction::Suspend),
            _ => None,
        }
    }

    /// The Lua-visible name of the action.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SessionAction::Logout => "logout",
            SessionAction::Reboot => "reboot",
            SessionAction::PowerOff => "poweroff",
            SessionAction::Suspend => "suspend",
        }
    }
}

/// Queue shared by the `wm.session` Lua closure and [`BehaviorRuntime`].
///
/// Cloning shares the same queue, mirroring `CommandTable`. The Lua side only
/// pushes; the compositor drains once per poll.
///
/// [`BehaviorRuntime`]: crate::BehaviorRuntime
#[derive(Clone, Debug, Default)]
pub struct SessionQueue(Rc<RefCell<Vec<SessionAction>>>);

impl SessionQueue {
    /// Appends one validated action.
    pub fn request(&self, action: SessionAction) {
        self.0.borrow_mut().push(action);
    }

    /// Takes every queued action in request order, leaving the queue empty.
    #[must_use]
    pub fn drain(&self) -> Vec<SessionAction> {
        std::mem::take(&mut *self.0.borrow_mut())
    }

    /// Number of actions waiting to be drained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    /// Whether no action is waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }
}

/// Fixed argv used to perform `action`.
///
/// `logout` prefers `loginctl` when the session id is a plain identifier;
/// otherwise it falls back to signalling this process, which the DRM frontend
/// handles by breaking its loop and dropping the KMS session. No caller ever
/// passes a shell or an arbitrary program.
#[must_use]
pub fn session_action_argv(action: SessionAction, session_id: Option<&str>) -> Vec<String> {
    match action {
        SessionAction::Logout => match session_id.filter(|id| valid_session_id(id)) {
            Some(id) => vec![
                "loginctl".to_owned(),
                "terminate-session".to_owned(),
                id.to_owned(),
            ],
            None => vec![
                "kill".to_owned(),
                "-TERM".to_owned(),
                std::process::id().to_string(),
            ],
        },
        SessionAction::Reboot => systemctl("reboot"),
        SessionAction::PowerOff => systemctl("poweroff"),
        SessionAction::Suspend => systemctl("suspend"),
    }
}

fn systemctl(verb: &str) -> Vec<String> {
    vec!["systemctl".to_owned(), verb.to_owned()]
}

/// Session ids accepted from `$XDG_SESSION_ID`.
///
/// The id is not shell-interpolated, but it is also not allowed to start with
/// `-`: that would turn it into an option for `loginctl`. Anything else odd
/// simply falls back to the self-SIGTERM path.
fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

/// Runs one action with a fixed argv, logging failures instead of panicking.
///
/// Called by the compositor after draining [`SessionQueue`]; never from a Lua
/// handler directly.
pub fn perform_session_action(action: SessionAction) {
    let session_id = std::env::var("XDG_SESSION_ID").ok();
    let argv = session_action_argv(action, session_id.as_deref());
    if let Err(error) = spawn_detached(&argv) {
        eprintln!("session `{}` failed: {error}", action.name());
        // A missing `loginctl` must not leave the user stuck in a session
        // they asked to end. The self-SIGTERM path still exits through the
        // frontend's signal handling (and KMS restore).
        if action == SessionAction::Logout && session_id.as_deref().is_some_and(valid_session_id) {
            let fallback = session_action_argv(SessionAction::Logout, None);
            if let Err(error) = spawn_detached(&fallback) {
                eprintln!("session `logout` fallback failed: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_the_documented_names() {
        for action in SessionAction::ALL {
            assert_eq!(SessionAction::parse(action.name()), Some(action));
        }
        for unknown in ["", "shutdown", "power-off", "halt", "Lock", "logout "] {
            // Surrounding whitespace is trimmed; the names themselves are
            // exact and case-sensitive.
            let expected = (unknown.trim() == "logout").then_some(SessionAction::Logout);
            assert_eq!(SessionAction::parse(unknown), expected, "{unknown:?}");
        }
    }

    #[test]
    fn queue_drains_in_order_and_empties() {
        let queue = SessionQueue::default();
        assert!(queue.is_empty());
        queue.request(SessionAction::Suspend);
        queue.request(SessionAction::Logout);
        queue.request(SessionAction::Reboot);
        assert_eq!(queue.len(), 3);

        assert_eq!(
            queue.drain(),
            vec![
                SessionAction::Suspend,
                SessionAction::Logout,
                SessionAction::Reboot
            ]
        );
        assert!(queue.is_empty());
        assert!(queue.drain().is_empty());
    }

    #[test]
    fn queue_clones_share_one_buffer() {
        let queue = SessionQueue::default();
        let clone = queue.clone();
        clone.request(SessionAction::PowerOff);
        assert_eq!(queue.drain(), vec![SessionAction::PowerOff]);
    }

    #[test]
    fn system_actions_use_fixed_systemctl_argv() {
        assert_eq!(
            session_action_argv(SessionAction::Reboot, None),
            ["systemctl", "reboot"]
        );
        assert_eq!(
            session_action_argv(SessionAction::PowerOff, Some("3")),
            ["systemctl", "poweroff"]
        );
        assert_eq!(
            session_action_argv(SessionAction::Suspend, Some("3")),
            ["systemctl", "suspend"]
        );
    }

    #[test]
    fn logout_prefers_loginctl_for_a_valid_session_id() {
        assert_eq!(
            session_action_argv(SessionAction::Logout, Some("3")),
            ["loginctl", "terminate-session", "3"]
        );
        assert_eq!(
            session_action_argv(SessionAction::Logout, Some("c2")),
            ["loginctl", "terminate-session", "c2"]
        );
    }

    #[test]
    fn logout_falls_back_to_self_sigterm() {
        let pid = std::process::id().to_string();
        for session_id in [None, Some(""), Some("-1"), Some("3; reboot"), Some("a b")] {
            let argv = session_action_argv(SessionAction::Logout, session_id);
            assert_eq!(argv, ["kill", "-TERM", pid.as_str()], "{session_id:?}");
        }
    }
}
