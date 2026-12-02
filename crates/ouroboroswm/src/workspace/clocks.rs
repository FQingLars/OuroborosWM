use super::*;

/// Per-object animation bookkeeping.
///
/// `active` only contains objects that declared `on_frame` and have not asked
/// to stop. `scanned` remembers the last tree size so an object spawned later
/// (a client window, a new UI node) is discovered on the next tick without
/// scanning the whole tree every idle frame.
#[derive(Debug, Default)]
pub(crate) struct FrameClock {
    /// Last dispatch per object, used for `event.dt_ms` with mixed intervals.
    pub(crate) last: HashMap<ObjectId, Instant>,
    pub(crate) active: HashSet<ObjectId>,
    /// Earliest next dispatch per active object.
    pub(crate) next_due: HashMap<ObjectId, Instant>,
    /// Objects whose `on_frame` returned `false`/`stop`; they are not re-armed
    /// until the configuration is rebuilt.
    pub(crate) finished: HashSet<ObjectId>,
    pub(crate) scanned: usize,
}

impl FrameClock {
    /// Re-arms an object that previously finished its `on_frame` animation.
    ///
    /// Lua uses this for event-driven transitions (open/close/minimize): the
    /// handler starts an animation and asks the engine for frames, then the
    /// animation stops itself when it reaches the final value.
    pub(crate) fn request(&mut self, object: ObjectId) {
        self.finished.remove(&object);
        self.active.insert(object);
        self.next_due.insert(object, Instant::now());
        self.last.remove(&object);
    }
}

/// Longest delta handed to Lua after a pause, sleep or debugger stop. It keeps
/// a one-shot animation from jumping to its end after the compositor resumes.
pub(crate) const MAX_FRAME_DT_MS: f64 = 100.0;

/// Per-object `on_timer` bookkeeping.
///
/// Timers are armed lazily on the first tick that sees the object, so the first
/// check after a spawn only asks for one frame. From then on `next_due` gates
/// both frame requests and dispatch: a one-second timer costs one frame per
/// second, not one per compositor poll.
#[derive(Debug, Default)]
pub(crate) struct TimerClock {
    pub(crate) entries: BTreeMap<ObjectId, TimerEntry>,
    /// Objects whose timer returned `stop`/errored (or disappeared); they stay
    /// quiet until the configuration is rebuilt.
    pub(crate) stopped: HashSet<ObjectId>,
    pub(crate) scanned: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TimerEntry {
    pub(crate) interval: Duration,
    pub(crate) next_due: Instant,
    /// Last dispatch (or arming) time; drives `event.dt_ms`.
    pub(crate) last_tick: Instant,
}
