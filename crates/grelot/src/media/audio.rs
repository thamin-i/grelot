//! Pulse streams are created, written, and stopped by one worker.
use super::{PCM_BYTES, PLAYBACK_BYTES, STREAMS, wire::Pcm};
use crate::diagnostics::{Event, Fault, Sink};
use grelot_core::{Id, Output, Revision};
use libpulse_binding::{
    callbacks::ListResult,
    context::{
        Context, FlagSet as ContextFlags, State as ContextState,
        subscribe::{Facility, InterestMaskSet, Operation as Change},
    },
    def::BufferAttr,
    mainloop::standard::{IterateResult, Mainloop},
    sample::{Format, Spec},
    stream::{FlagSet, SeekMode, State, Stream},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const PENDING: u64 = 0;
const START_CANCELLED: u64 = u64::MAX;
const POLL: Duration = Duration::from_millis(4);
const PROBE: Duration = Duration::from_millis(40);
const CONNECT: Duration = Duration::from_secs(1);
const CONFIRM: Duration = Duration::from_millis(350);
const PLAY_WINDOW: Duration = Duration::from_secs(2);
const _: () = assert!(STREAMS * PCM_BYTES <= PLAYBACK_BYTES);

#[derive(Default)]
struct PlaybackState {
    start: AtomicU64,
    cancelled: AtomicBool,
    finished: AtomicBool,
}

#[derive(Clone, Default)]
pub struct Ticket(Arc<PlaybackState>);
impl Ticket {
    pub fn cancel_pending(&self) {
        let _ = self.0.start.compare_exchange(
            PENDING,
            START_CANCELLED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
    pub fn cancel(&self) {
        self.cancel_pending();
        self.0.cancelled.store(true, Ordering::Release);
    }
    fn cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
            || self.0.start.load(Ordering::Acquire) == START_CANCELLED
    }
    pub fn finished(&self) -> bool {
        self.0.finished.load(Ordering::Acquire)
    }
    pub fn confirmed_at(&self) -> Option<u64> {
        match self.0.start.load(Ordering::Acquire) {
            START_CANCELLED | PENDING => None,
            at => Some(at - 1),
        }
    }
    fn mark_started(&self, at: u64) {
        let _ = self
            .0
            .start
            .compare_exchange(PENDING, at + 1, Ordering::AcqRel, Ordering::Acquire);
    }
}

struct Budget(Arc<AtomicUsize>);
impl Drop for Budget {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
struct Clip {
    revision: Revision,
    output: Output,
    pcm: Pcm,
    ticket: Ticket,
    session: u64,
    deadline: Instant,
    _budget: Budget,
}
impl Drop for Clip {
    fn drop(&mut self) {
        self.ticket.0.finished.store(true, Ordering::Release);
    }
}
#[derive(Clone, Copy)]
pub enum Scope {
    All,
    Output(Output),
}
impl Scope {
    fn matches(self, output: Output) -> bool {
        matches!(self, Self::All) || matches!(self,Self::Output(target) if target==output)
    }
}
enum Command {
    Play(Clip),
    Stop(Scope, Box<dyn FnOnce() + Send>),
}
const PROFILES: [&str; 9] = [
    "stereo",
    "mono",
    "surround-21",
    "surround-40",
    "surround-41",
    "surround-50",
    "surround-51",
    "surround-71",
    "surround-70",
];
struct SinkState {
    name: String,
    audible: bool,
    profile: u8,
    index: u32,
}

type Finished = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct GlobalStop {
    exited: Option<bool>,
    waiting: Option<Finished>,
}

#[derive(Default)]
struct Shared {
    global: Mutex<GlobalStop>,
    gain: AtomicU64,
    ready: AtomicBool,
    session: AtomicU64,
    profile: AtomicU8,
    shutdown: AtomicBool,
    admitted: Arc<AtomicUsize>,
}

pub struct Audio {
    tx: SyncSender<Command>,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}
impl Audio {
    pub fn new(volume: f64, log: Sink) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(STREAMS + 8);
        let shared = Arc::new(Shared::default());
        let next = shared.clone();
        let worker = thread::Builder::new()
            .name("grelot-audio".into())
            .spawn(move || {
                let confirmed = run(&next, &rx, &log);
                let mut global = next.global.lock().unwrap();
                global.exited = Some(confirmed);
                if let Some(done) = global.waiting.take().filter(|_| confirmed) {
                    done();
                }
            })?;
        let audio = Self {
            tx,
            shared,
            worker: Some(worker),
        };
        audio.set_gain(volume);
        Ok(audio)
    }
    pub fn set_gain(&self, gain: f64) {
        self.shared
            .gain
            .store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }
    pub fn session(&self) -> Option<u64> {
        let session = self.shared.session.load(Ordering::Acquire);
        (self.shared.ready.load(Ordering::Acquire) && gain(&self.shared) > 0.0).then_some(session)
    }
    pub fn output_profile(&self) -> &'static str {
        PROFILES[usize::from(self.shared.profile.load(Ordering::Acquire))]
    }
    pub fn play(
        &self,
        revision: Revision,
        output: Output,
        pcm: Pcm,
        session: u64,
    ) -> Option<Ticket> {
        if self.session() != Some(session) || pcm.bytes.len() > PCM_BYTES {
            return None;
        }
        self.shared
            .admitted
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < STREAMS).then_some(n + 1)
            })
            .ok()?;
        let ticket = Ticket::default();
        self.tx
            .try_send(Command::Play(Clip {
                revision,
                output,
                pcm,
                ticket: ticket.clone(),
                session,
                deadline: Instant::now() + PLAY_WINDOW,
                _budget: Budget(self.shared.admitted.clone()),
            }))
            .ok()?;
        Some(ticket)
    }
    pub fn suppress(&self, done: impl FnOnce() + Send + 'static) {
        let mut global = self.shared.global.lock().unwrap();
        if let Some(confirmed) = global.exited {
            drop(global);
            if confirmed {
                done();
            }
        } else {
            // A newer lock supersedes an unprocessed global generation. Its
            // fence still covers every stream and has dedicated capacity.
            global.waiting = Some(Box::new(done));
        }
    }

    pub fn stop(&self, scope: Scope, done: impl FnOnce() + Send + 'static) -> bool {
        self.tx
            .try_send(Command::Stop(scope, Box::new(done)))
            .is_ok()
    }
}
impl Drop for Audio {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn gain(shared: &Shared) -> f64 {
    f64::from_bits(shared.gain.load(Ordering::Acquire))
}
fn clock() -> u64 {
    (glib::monotonic_time().max(0) as u64) / 1000
}

type Ack = Rc<Cell<Option<bool>>>;
fn ack(flag: &Ack) -> Box<dyn FnMut(bool)> {
    let flag = flag.clone();
    Box::new(move |result| flag.set(Some(result)))
}
struct Playing {
    clip: Clip,
    stream: Stream,
    opened: Instant,
    offset: usize,
    uncorked: bool,
    next_timing: Instant,
    drain: Option<Ack>,
    deleting: bool,
    stopping: Option<Stopping>,
}
struct Stopping {
    cork: Ack,
    flush: Ack,
    teardown: Option<Ack>,
    since: Instant,
}
impl Stopping {
    fn confirmed(&self) -> bool {
        (self.cork.get() == Some(true) && self.flush.get() == Some(true))
            || self
                .teardown
                .as_ref()
                .is_some_and(|ack| ack.get() == Some(true))
    }
}
impl Playing {
    fn new(ctx: &mut Context, clip: Clip, sink: &str) -> Option<Self> {
        let spec = Spec {
            format: Format::S16le,
            channels: clip.pcm.channels,
            rate: clip.pcm.rate,
        };
        let packet = (spec.rate / 100) * u32::from(spec.channels) * 2;
        let attr = BufferAttr {
            maxlength: 10 * packet,
            tlength: 6 * packet,
            prebuf: (clip.pcm.bytes.len() as u32).min(2 * packet),
            minreq: packet,
            fragsize: u32::MAX,
        };
        let mut stream = Stream::new(ctx, "Notification", &spec, None)?;
        let ticket = clip.ticket.clone();
        stream.set_started_callback(Some(Box::new(move || ticket.mark_started(clock()))));
        stream
            .connect_playback(
                Some(sink),
                Some(&attr),
                FlagSet::START_CORKED | FlagSet::ADJUST_LATENCY | FlagSet::DONT_MOVE,
                None,
                None,
            )
            .ok()?;
        Some(Self {
            clip,
            stream,
            opened: Instant::now(),
            offset: 0,
            uncorked: false,
            next_timing: Instant::now(),
            drain: None,
            deleting: false,
            stopping: None,
        })
    }

    fn step(&mut self, ctx: &Context, enabled: bool, gain: f64) -> bool {
        let state = self.stream.get_state();
        if matches!(state, State::Failed | State::Terminated) {
            return true;
        }
        if !enabled || gain == 0.0 || self.opened.elapsed() > Duration::from_secs(7) {
            self.clip.ticket.cancel();
        }
        if let Some(stopping) = &mut self.stopping {
            let expired = stopping.since.elapsed() >= CONFIRM;
            if !self.deleting && (stopping.confirmed() || expired) {
                // libpulse reports Terminated when the server acknowledges
                // DELETE_PLAYBACK_STREAM. Hold the slot while that is pending.
                self.deleting = self.stream.disconnect().is_ok();
            }
            if stopping.since.elapsed() >= 2 * CONFIRM && stopping.teardown.is_none() {
                if let Some(index) = self.stream.get_index() {
                    let confirmed = Rc::new(Cell::new(None));
                    let flag = confirmed.clone();
                    ctx.introspect()
                        .kill_sink_input(index, move |ok| flag.set(Some(ok)));
                    stopping.teardown = Some(confirmed);
                }
            }
            return stopping
                .teardown
                .as_ref()
                .is_some_and(|ack| ack.get() == Some(true));
        }
        if state != State::Ready {
            // The stream is still corked, and no bytes have been written.
            if self.opened.elapsed() >= CONNECT {
                self.clip.ticket.cancel();
            }
            return false;
        }
        if self.deleting {
            return false;
        }
        // A server can report advancing PCM without sending STARTED.
        // Query timing until the first confirmation instead of requesting a
        // new timing update on every subsequent write.
        if self.uncorked
            && self.clip.ticket.confirmed_at().is_none()
            && !self.clip.ticket.cancelled()
        {
            if self
                .stream
                .get_timing_info()
                .is_some_and(|info| info.read_index_corrupt == 0 && info.read_index > 0)
            {
                self.clip.ticket.mark_started(clock());
            } else if Instant::now() >= self.next_timing {
                self.stream.update_timing_info(None);
                self.next_timing = Instant::now() + Duration::from_millis(100);
            }
        }
        if self.clip.ticket.cancelled() {
            let cork = Rc::new(Cell::new(None));
            let flush = Ack::default();
            self.stream.cork(Some(ack(&cork)));
            self.stream.flush(Some(ack(&flush)));
            self.stopping = Some(Stopping {
                cork,
                flush,
                teardown: None,
                since: Instant::now(),
            });
            return false;
        }
        if let Some(drained) = &self.drain {
            return match drained.get() {
                Some(true) => {
                    self.clip.ticket.mark_started(clock());
                    self.deleting = self.stream.disconnect().is_ok();
                    false
                }
                Some(false) => {
                    self.clip.ticket.cancel();
                    false
                }
                None => false,
            };
        }
        let pcm = &self.clip.pcm;
        let frame = usize::from(pcm.channels) * 2;
        if let Some(writable) = self.stream.writable_size() {
            // At most about 25ms are handed over per iteration.
            let count = writable
                .min(pcm.bytes.len() - self.offset)
                .min(pcm.rate as usize * frame / 40);
            let count = count / frame * frame;
            if count != 0 {
                let source = &pcm.bytes[self.offset..self.offset + count];
                let scaled: Vec<_> = source
                    .chunks_exact(2)
                    .flat_map(|sample| {
                        let amplitude = f64::from(i16::from_le_bytes([sample[0], sample[1]]));
                        ((amplitude * gain).round() as i16).to_le_bytes()
                    })
                    .collect();
                if self.clip.ticket.cancelled() {
                    return false;
                }
                if self
                    .stream
                    .write_copy(&scaled, 0, SeekMode::Relative)
                    .is_err()
                {
                    self.clip.ticket.cancel();
                    return false;
                }
                self.offset += count;
                if !self.uncorked && !self.clip.ticket.cancelled() {
                    self.stream.uncork(None);
                    self.uncorked = true;
                }
            }
        }
        if self.offset == pcm.bytes.len() {
            let drained = Rc::new(Cell::new(None));
            self.stream.drain(Some(ack(&drained)));
            self.drain = Some(drained);
        }
        false
    }
}

struct Server {
    context: Context,
    sink: Rc<RefCell<Option<SinkState>>>,
    request: Rc<Cell<bool>>,
    changed: Rc<Cell<bool>>,
    subscribed: Rc<Cell<Option<bool>>>,
    watching: bool,
    next_probe: Instant,
    connected: Instant,
}
impl Server {
    fn connect(ml: &Mainloop) -> Option<Self> {
        let mut context = Context::new(ml, "Grelot")?;
        context
            .connect(None, ContextFlags::NOAUTOSPAWN, None)
            .ok()?;
        Some(Self {
            context,
            sink: Rc::new(RefCell::new(None)),
            request: Rc::new(Cell::new(false)),
            changed: Rc::new(Cell::new(true)),
            subscribed: Rc::new(Cell::new(None)),
            watching: false,
            next_probe: Instant::now(),
            connected: Instant::now(),
        })
    }
    fn lost(&self) -> bool {
        match self.context.get_state() {
            ContextState::Ready => false,
            ContextState::Failed | ContextState::Terminated => true,
            _ => self.connected.elapsed() >= CONNECT,
        }
    }
    fn probe(&mut self, preferred: Option<&str>) {
        if self.context.get_state() != ContextState::Ready {
            return;
        }
        if !self.watching {
            let changed = self.changed.clone();
            let sink = self.sink.clone();
            self.context
                .set_subscribe_callback(Some(Box::new(move |facility, change, index| {
                    if facility == Some(Facility::Sink)
                        && change == Some(Change::Removed)
                        && sink
                            .borrow()
                            .as_ref()
                            .is_some_and(|sink| sink.index == index)
                    {
                        sink.borrow_mut().take();
                    }
                    changed.set(true);
                })));
            let subscribed = self.subscribed.clone();
            self.context
                .subscribe(InterestMaskSet::SINK | InterestMaskSet::SERVER, move |ok| {
                    subscribed.set(Some(ok))
                });
            self.watching = true;
        }
        if Instant::now() < self.next_probe || self.request.get() {
            return;
        }
        if self.subscribed.get() == Some(true)
            && !self.changed.get()
            && self.sink.borrow().is_some()
        {
            return;
        }
        self.changed.set(false);
        self.next_probe = Instant::now() + PROBE;
        self.request.set(true);
        let sink = self.sink.clone();
        let request = self.request.clone();
        let changed = self.changed.clone();
        let introspect = Rc::new(self.context.introspect());
        let lookup = {
            let introspect = introspect.clone();
            move |name: Option<&str>| {
                let Some(name) = name else {
                    sink.borrow_mut().take();
                    request.set(false);
                    return;
                };
                let result = Rc::new(RefCell::new(None));
                let sink = sink.clone();
                let request = request.clone();
                let changed = changed.clone();
                introspect.get_sink_info_by_name(name, move |item| match item {
                    ListResult::Item(info) => {
                        let name = info.channel_map.to_name();
                        let profile = PROFILES
                            .iter()
                            .position(|p| Some(*p) == name.as_deref())
                            .unwrap_or(0) as u8;
                        *result.borrow_mut() = info.name.as_ref().map(|n| SinkState {
                            name: n.to_string(),
                            audible: !info.mute,
                            profile,
                            index: info.index,
                        });
                    }
                    ListResult::End | ListResult::Error => {
                        // A pending graph change can temporarily return no
                        // match. Confirm loss through removal or disconnect.
                        if let Some(known) = result.borrow_mut().take() {
                            *sink.borrow_mut() = Some(known);
                        } else {
                            changed.set(true);
                        }
                        request.set(false);
                    }
                });
            }
        };
        if let Some(name) = preferred {
            lookup(Some(name));
        } else {
            introspect.get_server_info(move |info| lookup(info.default_sink_name.as_deref()));
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.context.disconnect();
    }
}

type Fence = (Scope, Finished);
fn run(shared: &Shared, rx: &Receiver<Command>, log: &Sink) -> bool {
    let Some(mut ml) = Mainloop::new() else {
        log.report(Event::Failure(Fault::Audio));
        return true;
    };
    let preferred = std::env::var("PULSE_SINK")
        .ok()
        .filter(|s| !s.is_empty() && !s.contains('\0'));
    let mut server = None::<Server>;
    let mut reconnect = Instant::now();
    let mut active = BTreeMap::<Id, Playing>::new();
    let mut pending = BTreeMap::<Id, Clip>::new();
    let mut fences = Vec::<Fence>::new();
    let mut suppression: Option<Finished> = None;
    'worker: while !shared.shutdown.load(Ordering::Acquire) {
        if server.is_none() && Instant::now() >= reconnect {
            server = Server::connect(&ml);
            reconnect = Instant::now() + Duration::from_millis(400);
        }
        for _ in 0..8 {
            match ml.iterate(false) {
                IterateResult::Success(0) => break,
                IterateResult::Success(_) => {}
                _ => break 'worker,
            }
        }
        if server.as_ref().is_some_and(Server::lost) {
            shared.ready.store(false, Ordering::Release);
            shared.session.fetch_add(1, Ordering::AcqRel);
            active.clear();
            pending.clear();
            server = None;
            log.report(Event::Failure(Fault::Audio));
        }
        if let Some(server) = &mut server {
            server.probe(preferred.as_deref());
        }
        let sink = server.as_ref().and_then(|s| {
            let state = s.sink.borrow();
            let sink = state.as_ref().filter(|sink| sink.audible)?;
            shared.profile.store(sink.profile, Ordering::Release);
            Some(sink.name.clone())
        });
        let available = sink.is_some() && gain(shared) > 0.0;
        if !available && shared.ready.swap(false, Ordering::AcqRel) {
            shared.session.fetch_add(1, Ordering::AcqRel);
        } else if available {
            shared.ready.store(true, Ordering::Release);
        }
        if let Some(done) = shared.global.lock().unwrap().waiting.take() {
            for playing in active.values() {
                playing.clip.ticket.cancel();
            }
            pending.clear();
            suppression = Some(done);
        }
        while let Ok(command) = rx.try_recv() {
            match command {
                Command::Play(clip) => {
                    if available
                        && clip.session == shared.session.load(Ordering::Acquire)
                        && !clip.ticket.cancelled()
                        && suppression.is_none()
                        && !fences.iter().any(|(scope, _)| scope.matches(clip.output))
                    {
                        let id = clip.revision.id;
                        if let Some(previous) = active.get(&id) {
                            previous.clip.ticket.cancel();
                        }
                        pending.insert(id, clip);
                    }
                }
                Command::Stop(scope, finished) => {
                    for p in active.values().filter(|p| scope.matches(p.clip.output)) {
                        p.clip.ticket.cancel();
                    }
                    pending.retain(|_, clip| !scope.matches(clip.output));
                    fences.push((scope, finished));
                }
            }
        }
        if let Some(server) = &mut server {
            active.retain(|_, p| !p.step(&server.context, available, gain(shared)));
            pending.retain(|_, clip| {
                available && !clip.ticket.cancelled() && Instant::now() < clip.deadline
            });
        }
        if let (Some(server), Some(name)) = (&mut server, sink) {
            let next: Vec<_> = pending
                .keys()
                .filter(|id| !active.contains_key(id))
                .copied()
                .collect();
            for id in next {
                let clip = pending.remove(&id).unwrap();
                if let Some(playing) = Playing::new(&mut server.context, clip, &name) {
                    active.insert(id, playing);
                }
            }
        } else {
            pending.clear();
        }
        let mut i = 0;
        while i < fences.len() {
            if active.values().any(|p| fences[i].0.matches(p.clip.output)) {
                i += 1;
            } else {
                let (_, done) = fences.swap_remove(i);
                done();
            }
        }
        if active.is_empty() {
            if let Some(done) = suppression.take() {
                done();
            }
        }
        thread::sleep(POLL);
    }
    shared.ready.store(false, Ordering::Release);
    let confirmed = active.is_empty();
    active.clear();
    drop(server);
    if let Some(done) = suppression.filter(|_| confirmed) {
        done();
    }
    confirmed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_confirmation_requires_both_replies_or_confirmed_teardown() {
        let cork = Ack::default();
        let flush = Ack::default();
        let teardown = Ack::default();
        let stopping = Stopping {
            cork: cork.clone(),
            flush: flush.clone(),
            teardown: Some(teardown.clone()),
            since: Instant::now(),
        };
        assert!(!stopping.confirmed());
        cork.set(Some(true));
        assert!(!stopping.confirmed());
        cork.set(None);
        flush.set(Some(true));
        assert!(!stopping.confirmed());
        cork.set(Some(true));
        assert!(stopping.confirmed());
        flush.set(Some(false));
        teardown.set(Some(false));
        assert!(!stopping.confirmed());
        teardown.set(Some(true));
        assert!(stopping.confirmed());
        assert!(Scope::All.matches(2));
        assert!(Scope::Output(1).matches(1));
        assert!(!Scope::Output(1).matches(2));
    }

    #[test]
    fn playback_start_is_latched_and_cannot_follow_cancellation() {
        let playing = Ticket::default();
        playing.mark_started(0);
        playing.mark_started(100);
        playing.cancel_pending();
        assert_eq!(playing.confirmed_at(), Some(0));
        assert!(!playing.cancelled());
        let pending = Ticket::default();
        pending.cancel_pending();
        pending.mark_started(55);
        assert!(pending.cancelled());
        assert!(pending.confirmed_at().is_none());
    }
}
