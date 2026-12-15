//! Only typed events cross the queue. Neither native messages nor third-party
//! error descriptions can become event fields.
use std::{
    collections::BTreeMap,
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
const QUEUE: usize = 256 - 32;
const INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fault {
    Audio,
    Storage,
    Media,
    ConfigWatch,
}
impl Fault {
    fn line(self) -> &'static str {
        match self {
            Self::Audio => "WARN audio playback_failed Playback unavailable.",
            Self::Storage => "ERROR storage write_failed Saved state unavailable.",
            Self::Media => "WARN media decode_failed Image omitted.",
            Self::ConfigWatch => {
                "WARN config watch_unavailable Automatic reload watch unavailable."
            }
        }
    }
}

pub struct UniqueOwner(String);

impl UniqueOwner {
    pub fn new(name: String) -> Option<Self> {
        (name.len() <= 255 && !name.contains('\0') && gio::dbus_is_unique_name(&name))
            .then_some(Self(name))
    }
}

pub enum Event {
    DisplayUnavailable,
    BusUnavailable,
    NameLost,
    NameConflict(UniqueOwner),
    NamesUnavailable,
    ChannelFailure,
    CapacityWarning,
    LinkLaunchFailed,
    Panic,
    ConfigFallback(grelot_config::Problem),
    ConfigRejected(grelot_config::Problem),
    Failure(Fault),
    Recovered(Fault),
    Retention(u64),
    RestartPending,
    Dispatch(u32),
}

#[derive(Clone)]
pub struct Sink {
    tx: SyncSender<Option<Event>>,
    drops: Arc<AtomicU64>,
    debug: bool,
}
fn dropped(count: &AtomicU64, n: u64) {
    let _ = count.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_add(n))
    });
}
impl Sink {
    pub fn report(&self, event: Event) {
        if !self.debug && matches!(event, Event::Dispatch(_)) {
            return;
        }
        if self.tx.try_send(Some(event)).is_err() {
            dropped(&self.drops, 1)
        }
    }
}

pub struct Writer {
    pub sink: Sink,
    stop: Arc<AtomicBool>,
    done: Receiver<()>,
}
impl Writer {
    pub fn start(output: impl Write + Send + 'static, debug: bool) -> Self {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let (finished, done) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let drops = Arc::new(AtomicU64::new(0));
        let mut worker = Worker {
            output,
            drops: drops.clone(),
            repeats: BTreeMap::new(),
        };
        thread::spawn(move || {
            worker.run(rx, &stopping);
            let _ = finished.send(());
        });
        Self {
            sink: Sink { tx, drops, debug },
            stop,
            done,
        }
    }
    pub fn shutdown(self) -> bool {
        self.stop.store(true, Ordering::Release);
        let _ = self.sink.tx.try_send(None);
        drop(self.sink);
        // Never join a blocked writer. The process may exit with stderr wedged.
        self.done.recv_timeout(Duration::from_millis(200)).is_ok()
    }
}

struct Worker<W> {
    output: W,
    drops: Arc<AtomicU64>,
    repeats: BTreeMap<Fault, u64>,
}
impl<W: Write> Worker<W> {
    fn line(&mut self, line: &str) {
        if writeln!(self.output, "{line}").is_err() {
            dropped(&self.drops, 1)
        }
    }
    fn losses(&mut self) {
        let count = self.drops.swap(0, Ordering::Relaxed);
        if count > 0 && writeln!(self.output, "INFO diagnostics dropped count={count}").is_err() {
            dropped(&self.drops, count)
        }
    }
    fn flush_fault(&mut self, code: Fault) {
        if let Some(n) = self.repeats.remove(&code) {
            if n > 0 {
                self.line(&format!("{} repeats={n}", code.line()));
            }
        }
    }
    fn flush_all(&mut self) {
        while let Some(&code) = self.repeats.keys().next() {
            self.flush_fault(code)
        }
        self.losses();
    }
    fn event(&mut self, event: Event) {
        match event {
            Event::Failure(f) => match self.repeats.get_mut(&f) {
                Some(n) => *n = n.saturating_add(1),
                None => {
                    self.line(f.line());
                    self.repeats.insert(f, 0);
                }
            },
            Event::Recovered(f) => self.flush_fault(f),
            Event::DisplayUnavailable => self.line("ERROR display unavailable X11 unavailable."),
            Event::BusUnavailable => self.line("ERROR bus unavailable Session bus unavailable."),
            Event::NameConflict(owner) => self.line(&format!(
                "ERROR bus name_conflict Existing owner {}.",
                owner.0
            )),
            Event::NameLost => self.line("ERROR bus name_lost Service name lost."),
            Event::NamesUnavailable => {
                self.line("ERROR bus names_unavailable Unable to acquire the service names.")
            }
            Event::ChannelFailure => {
                self.line("ERROR runtime channel_failed Presentation channel unavailable.")
            }
            Event::LinkLaunchFailed => {
                self.line("WARN links launch_failed Unable to open the link.")
            }
            Event::CapacityWarning => {
                self.line("WARN lifecycle capacity Notification capacity exceeded.")
            }
            Event::Panic => self.line("ERROR runtime panic Internal failure."),
            Event::ConfigFallback(problem) => {
                self.line(&format!("WARN config fallback Using defaults. {problem}"))
            }
            Event::ConfigRejected(problem) => self.line(&format!(
                "WARN config reload_rejected Keeping active settings. {problem}"
            )),
            Event::Retention(n) => self.line(&format!("INFO storage retention_removed count={n}")),
            Event::RestartPending => {
                self.line("INFO config restart_pending Restart required for behavior.icon_mode.")
            }
            Event::Dispatch(n) => self.line(&format!("DEBUG runtime dispatch count={n}")),
        }
    }
    fn run(&mut self, rx: Receiver<Option<Event>>, stop: &AtomicBool) {
        let mut deadline = Instant::now() + INTERVAL;
        loop {
            if stop.load(Ordering::Acquire) {
                for e in rx.try_iter().take(QUEUE).flatten() {
                    self.event(e)
                }
                break;
            }
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(None) => break,
                Ok(Some(e)) => {
                    self.event(e);
                    self.losses();
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if Instant::now() >= deadline {
                self.flush_all();
                deadline = Instant::now() + INTERVAL;
            }
        }
        self.flush_all();
    }
}
