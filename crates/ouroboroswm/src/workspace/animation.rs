use super::*;

impl Workspace {
    pub fn animations_active(&self, now: Instant) -> bool {
        self.behavior.has_frame_handlers()
            && (self.frames.scanned != self.tree.len()
                || self.frames.active.iter().any(|object| {
                    self.frames
                        .next_due
                        .get(object)
                        .is_none_or(|due| *due <= now)
                }))
    }

    /// Runs every active `on_frame` handler with the real time since the
    /// previous animation frame.
    ///
    /// Returns `true` when at least one handler ran, so the caller can mark the
    /// output dirty. Handler errors and malformed results are logged and the
    /// object is removed from the animation set (per-object isolation).
    pub fn tick_frame(&mut self, now: Instant) -> bool {
        if !self.behavior.has_frame_handlers() {
            self.frames = FrameClock::default();
            return false;
        }

        if self.frames.scanned != self.tree.len() {
            self.frames.scanned = self.tree.len();
            self.frames
                .finished
                .retain(|object| self.tree.contains(*object));
            let ids = self.tree.preorder();
            for id in ids {
                if !self.frames.finished.contains(&id)
                    && !self.frames.active.contains(&id)
                    && self.behavior.is_frame_target(self.shell.inspector(), id)
                {
                    self.frames.active.insert(id);
                    self.frames.next_due.insert(id, now);
                }
            }
        }

        if self.frames.active.is_empty() {
            self.frames.last.clear();
            self.frames.next_due.clear();
            return false;
        }

        let targets: Vec<ObjectId> = self
            .frames
            .active
            .iter()
            .copied()
            .filter(|id| self.frames.next_due.get(id).is_none_or(|due| *due <= now))
            .collect();
        if targets.is_empty() {
            return false;
        }

        let mut ran = false;
        for id in targets {
            if !self.tree.contains(id) {
                self.frames.active.remove(&id);
                self.frames.next_due.remove(&id);
                self.frames.last.remove(&id);
                self.frames.finished.insert(id);
                continue;
            }
            // The first frame after idle uses `dt = 0`: there is no meaningful
            // elapsed time and a large jump would finish one-shot animations
            // instantly.
            let dt_ms = self.frames.last.get(&id).map_or(0.0, |last| {
                now.saturating_duration_since(*last).as_secs_f64() * 1000.0
            });
            let dt_ms = dt_ms.clamp(0.0, MAX_FRAME_DT_MS);
            let Some(outcome) = self.behavior.dispatch_frame(
                &self.tree,
                self.shell.inspector(),
                Some(&self.styles),
                &self.names,
                id,
                dt_ms,
            ) else {
                self.frames.active.remove(&id);
                self.frames.next_due.remove(&id);
                self.frames.last.remove(&id);
                self.frames.finished.insert(id);
                self.presentations.remove(&id);
                continue;
            };
            ran = true;
            self.frames.last.insert(id, now);
            let interval = self.behavior.frame_interval_ms(self.shell.inspector(), id);
            self.frames
                .next_due
                .insert(id, now + std::time::Duration::from_millis(interval));
            let has_presentation = outcome.presentation.is_some();
            let stop = outcome.stop || !outcome.errors.is_empty();
            let failed = self.apply_outcome(id, outcome).is_err();
            if !has_presentation || stop || failed {
                self.presentations.remove(&id);
            }
            if stop || failed {
                self.frames.active.remove(&id);
                self.frames.next_due.remove(&id);
                self.frames.last.remove(&id);
                self.frames.finished.insert(id);
            }
        }
        ran
    }

    /// Runs any pending `on_frame` transitions to completion.
    ///
    /// Offscreen frontends (`--dump-frame`, `--capture`) have no presentation
    /// loop, so a freshly opened window would otherwise render its first
    /// animation frame (often fully transparent). This is intentionally a
    /// fixed number of simulated ticks, not a real sleep.
    pub fn finish_animations(&mut self) {
        let start = Instant::now();
        for step in 0..90 {
            self.tick_frame(start + std::time::Duration::from_millis(step * 20));
        }
    }

    /// Whether a timer wants a frame right now.
    ///
    /// An unscanned tree reports `true` once so newly spawned timer objects are
    /// armed on the next frame; after that only a due timer does. Idle output
    /// therefore neither renders animation frames nor dispatches timers.
    #[must_use]
    pub fn timers_active(&self, now: Instant) -> bool {
        self.behavior.has_timer_handlers()
            && (self.timers.scanned != self.tree.len()
                || self
                    .timers
                    .entries
                    .values()
                    .any(|entry| entry.next_due <= now))
    }

    /// Earliest frame/timer deadline, if any.
    ///
    /// Idle frontends pass this to `poll(2)` so a 30 fps wallpaper wakes at
    /// ~33 ms instead of busy-looping, while a 1 s clock wakes exactly once a
    /// second. `None` means no scheduled work and the frontend may use its
    /// periodic config/autosave bound.
    #[must_use]
    pub fn next_wakeup(&self) -> Option<Instant> {
        let frames = self
            .frames
            .active
            .iter()
            .filter_map(|object| self.frames.next_due.get(object).copied());
        let timers = self.timers.entries.values().map(|entry| entry.next_due);
        frames.chain(timers).min()
    }

    /// Arms newly seen `on_timer` targets and dispatches every timer that is
    /// due at `now`.
    ///
    /// Returns `true` when at least one handler ran. `event.dt_ms` is the real
    /// elapsed time since the previous tick of that timer (the arm time for the
    /// first tick, which is normally the interval). A timer is re-armed from
    /// `now`, so a delayed tick does not cause a burst of catch-up ticks.
    /// Handler errors and `{ stop = true }` isolate to that object and stop its
    /// timer until the configuration is rebuilt.
    pub fn tick_timers(&mut self, now: Instant) -> bool {
        if !self.behavior.has_timer_handlers() {
            self.timers = TimerClock::default();
            return false;
        }
        self.sync_timers(now);
        if self.timers.entries.is_empty() {
            return false;
        }

        let due: Vec<ObjectId> = self
            .timers
            .entries
            .iter()
            .filter(|(_, entry)| entry.next_due <= now)
            .map(|(id, _)| *id)
            .collect();
        let mut ran = false;
        for id in due {
            if !self.tree.contains(id) {
                self.stop_timer(id);
                continue;
            }
            let Some(entry) = self.timers.entries.get(&id).copied() else {
                continue;
            };
            let dt_ms = now.saturating_duration_since(entry.last_tick).as_secs_f64() * 1000.0;
            let Some(outcome) = self.behavior.dispatch_timer(
                &self.tree,
                self.shell.inspector(),
                Some(&self.styles),
                &self.names,
                id,
                dt_ms,
            ) else {
                self.stop_timer(id);
                continue;
            };
            ran = true;
            let stop = outcome.stop || !outcome.errors.is_empty();
            let failed = self.apply_outcome(id, outcome).is_err();
            if stop || failed {
                self.stop_timer(id);
            } else {
                match now.checked_add(entry.interval) {
                    Some(next_due) => {
                        if let Some(entry) = self.timers.entries.get_mut(&id) {
                            entry.last_tick = now;
                            entry.next_due = next_due;
                        }
                    }
                    None => self.stop_timer(id),
                }
            }
        }
        ran
    }

    /// Arms `on_timer` objects that appeared since the last scan.
    pub(crate) fn sync_timers(&mut self, now: Instant) {
        if self.timers.scanned == self.tree.len() {
            return;
        }
        self.timers.scanned = self.tree.len();
        self.timers.entries.retain(|id, _| self.tree.contains(*id));
        self.timers.stopped.retain(|id| self.tree.contains(*id));
        for id in self.tree.preorder() {
            if self.timers.entries.contains_key(&id) || self.timers.stopped.contains(&id) {
                continue;
            }
            if !self.behavior.is_timer_target(self.shell.inspector(), id) {
                continue;
            }
            let interval = Duration::from_millis(
                self.behavior
                    .timer_interval_ms(self.shell.inspector(), id)
                    .max(1),
            );
            let Some(next_due) = now.checked_add(interval) else {
                self.timers.stopped.insert(id);
                continue;
            };
            self.timers.entries.insert(
                id,
                TimerEntry {
                    interval,
                    next_due,
                    last_tick: now,
                },
            );
        }
    }

    pub(crate) fn stop_timer(&mut self, id: ObjectId) {
        self.timers.entries.remove(&id);
        self.timers.stopped.insert(id);
    }
}
