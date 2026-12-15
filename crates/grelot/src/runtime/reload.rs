//! File notifications request a fresh validation. Only the service context
//! decides when a completed read can replace the active preferences.
use super::{
    Input,
    channel::{Permit, Port},
};
use crate::diagnostics::{Event, Fault, Sink};
use gio::{DBusMethodInvocation, prelude::*};
use grelot_config::{Candidate, Problem};
use std::{
    collections::VecDeque,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{self, SyncSender},
};

const MANUAL_LIMIT: usize = 32;
const WATCH_RETRY: u64 = 750;

#[derive(Default)]
struct Schedule {
    change: u64,
    due: Option<u64>,
}
impl Schedule {
    fn changed(&mut self, now: u64, debounce: u64) {
        self.change = self
            .change
            .checked_add(1)
            .expect("configuration change counter");
        self.due = Some(now.saturating_add(debounce));
    }

    fn automatic_ready(&self, now: u64) -> bool {
        self.due.is_some_and(|deadline| deadline <= now)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    fn read(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            dev: meta.dev(),
            inode: meta.ino(),
            len: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

struct Read {
    change: u64,
    reply: Permit<Input>,
}

pub(super) struct Validated {
    change: u64,
    before: Option<Stamp>,
    after: Option<Stamp>,
    result: Result<Candidate, Problem>,
}

#[derive(Clone, PartialEq, Eq)]
struct Target {
    directory: PathBuf,
    entry: PathBuf,
    identity: (u64, u64),
}
impl Target {
    fn new(directory: &Path, entry: &Path) -> Option<Self> {
        let dir = fs::metadata(directory).ok()?;
        dir.is_dir().then(|| Self {
            directory: directory.into(),
            entry: entry.into(),
            identity: (dir.dev(), dir.ino()),
        })
    }

    fn for_path(file: &Path) -> Vec<Self> {
        let Some(directory) = file.parent() else {
            return Vec::new();
        };
        let mut targets = Vec::new();
        let mut child = file;
        for ancestor in directory.ancestors() {
            if let Some(target) = Self::new(ancestor, child) {
                targets.push(target);
                // The guardian sees replacement of the actual directory,
                // or of the nearest directory while the path is incomplete.
                if let Some(guardian) = ancestor.parent().and_then(|p| Self::new(p, ancestor)) {
                    targets.push(guardian);
                }
                break;
            }
            child = ancestor;
        }
        targets
    }
}

struct Watch {
    target: Target,
    monitor: gio::FileMonitor,
    cancelled: Option<glib::SignalHandlerId>,
}
impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(handler) = self.cancelled.take() {
            self.monitor.disconnect(handler);
        }
        self.monitor.cancel();
    }
}

pub(super) struct Reload {
    path: Option<PathBuf>,
    enabled: bool,
    debounce: u64,
    schedule: Schedule,
    input: Port<Input>,
    work: SyncSender<Read>,
    in_flight: Option<bool>,
    waiting: VecDeque<DBusMethodInvocation>,
    watches: Vec<Watch>,
    watch_id: u64,
    watch_retry: Option<u64>,
    watching_failed: bool,
    log: Sink,
}

impl Reload {
    pub fn new(path: Option<PathBuf>, input: Port<Input>, log: Sink) -> Self {
        let (work, reads) = mpsc::sync_channel::<Read>(1);
        std::thread::spawn({
            let path = path.clone();
            move || {
                while let Ok(Read { change, reply }) = reads.recv() {
                    let before = path.as_deref().and_then(Stamp::read);
                    let result = grelot_config::load(path.as_deref());
                    let after = path.as_deref().and_then(Stamp::read);
                    if !reply.send(Input::Reloaded(Box::new(Validated {
                        change,
                        before,
                        after,
                        result,
                    }))) {
                        break;
                    }
                }
            }
        });
        Self {
            path,
            enabled: false,
            debounce: 250,
            schedule: Schedule::default(),
            input,
            work,
            in_flight: None,
            waiting: VecDeque::new(),
            watches: Vec::new(),
            watch_id: 0,
            watch_retry: None,
            watching_failed: false,
            log,
        }
    }

    pub fn settings(
        &mut self,
        config: &grelot_config::Config,
        now: u64,
        changed: &Rc<dyn Fn(u64)>,
    ) {
        self.debounce = config.reload_debounce_ms;
        if self.enabled == config.auto_reload {
            return;
        }
        self.enabled = config.auto_reload;
        if self.enabled {
            self.monitor(now, changed);
        } else {
            self.watch_id += 1;
            self.watches.clear();
            self.watch_retry = None;
            self.schedule.due = None;
        }
    }

    pub fn monitor_event(&mut self, generation: u64, now: u64, changed: &Rc<dyn Fn(u64)>) {
        if self.enabled && generation == self.watch_id {
            self.schedule.changed(now, self.debounce);
            self.monitor(now, changed);
        }
    }

    fn monitor(&mut self, now: u64, changed: &Rc<dyn Fn(u64)>) {
        if !self.enabled {
            return;
        }
        let targets = self.path.as_deref().map_or_else(Vec::new, Target::for_path);
        if !targets.is_empty()
            && targets.len() == self.watches.len()
            && self
                .watches
                .iter()
                .zip(&targets)
                .all(|(watch, target)| &watch.target == target && !watch.monitor.is_cancelled())
        {
            self.watch_retry = None;
            return;
        }
        self.watch_id += 1;
        self.watches.clear();
        let mut failed = targets.is_empty();
        for target in targets {
            let directory = gio::File::for_path(&target.directory);
            let flags = gio::FileMonitorFlags::WATCH_MOVES | gio::FileMonitorFlags::WATCH_MOUNTS;
            let Ok(monitor) = directory.monitor_directory(flags, gio::Cancellable::NONE) else {
                failed = true;
                continue;
            };
            monitor.set_rate_limit(0);
            let id = self.watch_id;
            let directory = target.directory.clone();
            let entry = target.entry.clone();
            let change_event = changed.clone();
            monitor.connect_changed(move |_, file, other, kind| {
                // A completion hint does not represent another write.
                if kind == gio::FileMonitorEvent::ChangesDoneHint {
                    return;
                }
                let file = file.path();
                let other = other.and_then(gio::File::path);
                if file.as_ref() == Some(&entry)
                    || other.as_ref() == Some(&entry)
                    || (file.as_ref() == Some(&directory)
                        && matches!(
                            kind,
                            gio::FileMonitorEvent::Deleted
                                | gio::FileMonitorEvent::Moved
                                | gio::FileMonitorEvent::MovedOut
                                | gio::FileMonitorEvent::Unmounted
                                | gio::FileMonitorEvent::PreUnmount
                                | gio::FileMonitorEvent::Renamed
                        ))
                {
                    change_event(id);
                }
            });
            let cancellation = changed.clone();
            let cancelled = monitor.connect_notify_local(Some("cancelled"), move |monitor, _| {
                if monitor.is_cancelled() {
                    cancellation(id);
                }
            });
            self.watches.push(Watch {
                target,
                monitor,
                cancelled: Some(cancelled),
            });
        }
        // The file can appear between choosing an ancestor and installing
        // the watch. Re-read it even when the editor won that race.
        if !failed && self.path.as_deref().and_then(Stamp::read).is_some() {
            self.schedule.changed(now, self.debounce);
        }
        if failed != self.watching_failed {
            self.log.report(if failed {
                Event::Failure(Fault::ConfigWatch)
            } else {
                Event::Recovered(Fault::ConfigWatch)
            });
            self.watching_failed = failed;
        }
        self.watch_retry = failed.then_some(now.saturating_add(WATCH_RETRY));
        // Retry retargeting promptly if a directory appeared or was changed
        // between computing the watch set and arming it.
        if !failed
            && self.path.as_deref().is_some_and(|p| {
                Target::for_path(p)
                    .iter()
                    .ne(self.watches.iter().map(|w| &w.target))
            })
        {
            self.watch_retry = Some(now);
        }
    }

    pub fn request(
        &mut self,
        invocation: DBusMethodInvocation,
    ) -> Result<(), DBusMethodInvocation> {
        if self.waiting.len() == MANUAL_LIMIT {
            return Err(invocation);
        }
        self.waiting.push_back(invocation);
        self.schedule.due = None;
        Ok(())
    }

    pub fn next_deadline(&self, available: bool) -> Option<u64> {
        [
            self.watch_retry,
            if available && self.in_flight.is_none() {
                self.schedule.due
            } else {
                None
            },
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn tick(&mut self, now: u64, changed: &Rc<dyn Fn(u64)>, available: bool) -> bool {
        if self.watch_retry.is_some_and(|due| due <= now) {
            self.monitor(now, changed);
        }
        let manual = !self.waiting.is_empty();
        if self.in_flight.is_some()
            || !available
            || (!manual && !self.schedule.automatic_ready(now))
        {
            return true;
        }
        let Some(reply) = self.input.reserve(true) else {
            // Retain every manual reply and allow the inbox to drain.
            self.schedule.due = Some(now.saturating_add(1));
            return true;
        };
        let change = self.schedule.change;
        if self.work.try_send(Read { change, reply }).is_err() {
            return false;
        }
        self.in_flight = Some(manual);
        self.schedule.due = None;
        true
    }

    pub fn finish(
        &mut self,
        finished: Validated,
        now: u64,
    ) -> Option<(Option<DBusMethodInvocation>, Result<Candidate, Problem>)> {
        let manual = self.in_flight.take()?;
        if !manual && (!self.enabled || !self.waiting.is_empty()) {
            return None;
        }
        let current = self.path.as_deref().and_then(Stamp::read);
        let fresh = finished.change == self.schedule.change
            && finished.before == finished.after
            && finished.after == current;
        if !fresh {
            if self.schedule.due.is_none() && self.enabled {
                self.schedule.changed(now, self.debounce);
            }
            return None;
        }
        self.schedule.due = None;
        let reply = if manual {
            self.waiting.pop_front()
        } else {
            None
        };
        Some((reply, finished.result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_cancelled_gio_watch_is_replaced_and_rechecks_the_file() {
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/defaults.toml");
                let (port, _inbox) = super::super::channel::pair().unwrap();
                let writer = crate::diagnostics::Writer::start(std::io::sink(), false);
                let mut reload = Reload::new(Some(path), port, writer.sink.clone());
                let observed = Rc::new(std::cell::Cell::new(None));
                let changed: Rc<dyn Fn(u64)> = {
                    let observed = observed.clone();
                    Rc::new(move |id| observed.set(Some(id)))
                };
                reload.settings(&grelot_config::builtins().settings.config, 10, &changed);
                let first = reload.watch_id;
                let monitor = reload.watches[0].monitor.clone();
                assert!(monitor.cancel());
                assert_eq!(observed.get(), Some(first));
                reload.monitor_event(first, 20, &changed);
                assert!(reload.watch_id > first);
                assert!(reload.watches.iter().all(|w| !w.monitor.is_cancelled()));
                assert_eq!(reload.schedule.due, Some(270));
                drop(reload);
                assert_eq!(observed.get(), Some(first));
                writer.shutdown();
            })
            .unwrap();
    }

    #[test]
    fn stale_validation_cannot_publish_after_a_newer_file_event() {
        let (port, _inbox) = super::super::channel::pair().unwrap();
        let writer = crate::diagnostics::Writer::start(std::io::sink(), false);
        let mut reload = Reload::new(None, port, writer.sink.clone());
        reload.enabled = true;
        reload.in_flight = Some(false);
        reload.schedule.changed(30, 250);
        let candidate = || Validated {
            change: 0,
            before: None,
            after: None,
            result: Ok(grelot_config::builtins()),
        };
        assert!(reload.finish(candidate(), 31).is_none());
        assert_eq!(reload.schedule.due, Some(280));
        reload.in_flight = Some(false);
        let current = Validated {
            change: 1,
            ..candidate()
        };
        assert!(reload.finish(current, 281).is_some());
        assert_eq!(reload.schedule.due, None);
        drop(reload);
        writer.shutdown();
    }

    #[test]
    fn one_trailing_deadline_including_custom_and_zero_delays() {
        let mut jobs = Schedule::default();
        for change in [5, 10, 25] {
            jobs.changed(change, 250);
        }
        assert!(!jobs.automatic_ready(274));
        assert!(jobs.automatic_ready(275));
        assert_eq!(jobs.change, 3);
        jobs.changed(276, 17);
        assert!(!jobs.automatic_ready(292));
        assert!(jobs.automatic_ready(293));
        jobs.changed(294, 0);
        assert!(jobs.automatic_ready(294));
    }
}
