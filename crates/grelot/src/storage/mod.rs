//! Ordered persistence. The preparation thread strips the raw body before the
//! database thread receives a save. Only the latter thread accesses SQLite.
mod database;
mod files;

use crate::diagnostics::{Event, Fault, Sink};
use database::Store;
use grelot_config::Settings;
use grelot_core::{Notice, Recovered, Row, Urgency};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SAVES: usize = 224;
const SAVED_LIFETIMES: usize = 4096;
const SAVE_BYTES: usize = 16 * 1024 * 1024;
const RECOVERED_DELETES: usize = 32;
const INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
struct Limits {
    hours: u64,
    count: u64,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Policy {
    pub saving: bool,
    limits: Option<Limits>,
}

impl Policy {
    pub fn from_settings(settings: &Settings, valid: bool) -> Self {
        Self {
            saving: settings.pending.persistent,
            limits: valid.then_some(Limits {
                hours: settings.pending.max_age_hours,
                count: settings.pending.max_saved_items,
            }),
        }
    }
}

struct Record {
    app: String,
    summary: String,
    body: String,
    timestamp: u64,
    urgency: Urgency,
    category: Option<String>,
}

impl Record {
    fn new(notice: &Notice, timestamp: u64) -> Self {
        Self {
            app: notice.app_name.clone(),
            summary: notice.summary.clone(),
            body: notice.body.clone(),
            timestamp,
            urgency: notice.urgency,
            category: notice.category.clone(),
        }
    }

    fn bytes(&self) -> usize {
        self.app.len()
            + self.summary.len()
            + self.body.len()
            + self.category.as_ref().map_or(0, String::len)
    }
}

enum Incoming {
    Filter(Record),
    Ready(Work),
}

enum Work {
    Save(Record),
    Erase,
    Delete(Row),
    DeleteThrough(Row),
    Purge,
    Page(Row),
    Policy { policy: Policy, startup: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Ticket {
    serial: u64,
    generation: u64,
}

struct Job<T> {
    ticket: Ticket,
    life: u64,
    kind: T,
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<Job<Incoming>>,
    tracked: BTreeMap<u64, Ticket>,
    serial: u64,
    generation: u64,
    released: u64,
    saves: usize,
    bytes: usize,
    closing: bool,
}

impl Queue {
    fn push(&mut self, life: u64, kind: Incoming) -> Ticket {
        self.serial += 1;
        let ticket = Ticket {
            serial: self.serial,
            generation: self.generation,
        };
        self.messages.push_back(Job { ticket, life, kind });
        if life != 0 {
            self.tracked.insert(life, ticket);
        }
        ticket
    }

    fn pop(&mut self) -> Option<Job<Incoming>> {
        let job = self.messages.pop_front()?;
        if let Incoming::Filter(record) = &job.kind {
            self.saves -= 1;
            self.bytes -= record.bytes();
        }
        Some(job)
    }

    fn discard_save(&mut self, life: u64) {
        let Some(ticket) = self.tracked.get(&life) else {
            return;
        };
        if ticket.generation != self.generation {
            return;
        }
        if let Some(position) = self
            .messages
            .iter()
            .rposition(|job| job.ticket == *ticket && matches!(job.kind, Incoming::Filter(_)))
        {
            if let Some(Job {
                kind: Incoming::Filter(record),
                ..
            }) = self.messages.remove(position)
            {
                self.saves -= 1;
                self.bytes -= record.bytes();
            }
        }
    }

    fn erase(&mut self, life: u64) {
        if !self.tracked.contains_key(&life) {
            return;
        }
        self.discard_save(life);
        if let Some(queued) = self.messages.iter().rev().find(|job| {
            job.life == life
                && job.ticket.generation == self.generation
                && matches!(job.kind, Incoming::Ready(Work::Erase))
        }) {
            // Any intervening save was still in this queue and was cancelled
            // above. Reuse the already reserved invalidation.
            self.tracked.insert(life, queued.ticket);
        } else {
            self.push(life, Incoming::Ready(Work::Erase));
        }
    }

    fn retire(&mut self, life: u64, ticket: Ticket) {
        if self.tracked.get(&life) == Some(&ticket) {
            self.tracked.remove(&life);
        }
    }
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

pub(crate) enum ResultEvent {
    Saved {
        life: u64,
        serial: u64,
        saved: bool,
    },
    Page {
        generation: u64,
        rows: Vec<Recovered>,
        complete: bool,
    },
    Removed(Vec<Row>),
    Purged {
        generation: u64,
        count: Option<u64>,
    },
}

pub(crate) struct Worker {
    shared: Shared,
    threads: Option<(JoinHandle<()>, JoinHandle<()>)>,
    log: Sink,
}

impl Worker {
    pub fn spawn(
        path: Option<PathBuf>,
        plain: fn(&str) -> String,
        log: Sink,
        emit: impl FnMut(ResultEvent) + Send + 'static,
    ) -> Self {
        let shared: Shared = Arc::default();
        let (prepared, work) = mpsc::sync_channel(1);
        let prepare = thread::spawn({
            let shared = shared.clone();
            move || loop {
                let job = {
                    let mut queue = pop_wait(&shared);
                    queue.pop()
                };
                let Some(Job { ticket, life, kind }) = job else {
                    break;
                };
                let kind = match kind {
                    Incoming::Filter(mut record) => {
                        record.body = plain(&record.body);
                        Work::Save(record)
                    }
                    Incoming::Ready(work) => work,
                };
                if prepared.send(Job { ticket, life, kind }).is_err() {
                    break;
                }
            }
        });
        let writer = thread::spawn({
            let shared = shared.clone();
            let log = log.clone();
            move || {
                let mut writer = Writer {
                    shared,
                    path,
                    policy: Policy::default(),
                    store: None,
                    mapped: BTreeMap::new(),
                    recovered: Default::default(),
                    recovery_watermark: 0,
                    erase_retry: BTreeMap::new(),
                    log,
                    failed: false,
                    emit,
                };
                let mut next = Instant::now() + INTERVAL;
                loop {
                    if Instant::now() >= next {
                        writer.maintenance();
                        next = Instant::now() + INTERVAL;
                    }
                    match work.recv_timeout(next.saturating_duration_since(Instant::now())) {
                        Ok(job) => writer.apply(job),
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => {
                            writer.maintenance();
                            break;
                        }
                    }
                }
            }
        });
        Self {
            shared,
            threads: Some((prepare, writer)),
            log,
        }
    }

    pub fn save(&self, life: u64, notice: &Notice, timestamp: u64) -> Option<u64> {
        if notice.transient {
            return None;
        }
        let bytes = notice.app_name.len()
            + notice.summary.len()
            + notice.body.len()
            + notice.category.as_ref().map_or(0, String::len);
        let (lock, wake) = &*self.shared;
        let mut queue = lock.lock().unwrap();
        queue.discard_save(life);
        let serial = if queue.saves >= SAVES
            || bytes > SAVE_BYTES - queue.bytes
            || (!queue.tracked.contains_key(&life) && queue.tracked.len() >= SAVED_LIFETIMES)
        {
            queue.erase(life);
            self.log.report(Event::Failure(Fault::Storage));
            None
        } else {
            queue.saves += 1;
            queue.bytes += bytes;
            Some(
                queue
                    .push(life, Incoming::Filter(Record::new(notice, timestamp)))
                    .serial,
            )
        };
        wake.notify_one();
        serial
    }

    pub fn erase(&self, life: u64) {
        let (lock, wake) = &*self.shared;
        lock.lock().unwrap().erase(life);
        wake.notify_one();
    }

    pub fn delete(&self, row: Row) -> bool {
        let (lock, wake) = &*self.shared;
        let mut queue = lock.lock().unwrap();
        let deletes = queue
            .messages
            .iter()
            .filter(|job| matches!(job.kind, Incoming::Ready(Work::Delete(_))));
        let mut count = 0;
        for job in deletes {
            if matches!(job.kind, Incoming::Ready(Work::Delete(id)) if id == row) {
                return true;
            }
            count += 1;
        }
        if count >= RECOVERED_DELETES {
            self.log.report(Event::Failure(Fault::Storage));
            return false;
        }
        queue.push(0, Incoming::Ready(Work::Delete(row)));
        wake.notify_one();
        true
    }

    pub fn delete_through(&self, through: Row) {
        let (lock, wake) = &*self.shared;
        let mut queue = lock.lock().unwrap();
        let generation = queue.generation;
        if queue.messages.iter().any(|job| {
            job.ticket.generation == generation
                && matches!(job.kind, Incoming::Ready(Work::DeleteThrough(row)) if row >= through)
        }) {
            return;
        }
        queue.push(0, Incoming::Ready(Work::DeleteThrough(through)));
        wake.notify_one();
    }

    pub fn purge(&self) -> u64 {
        let (lock, wake) = &*self.shared;
        let mut queue = lock.lock().unwrap();
        queue.generation += 1;
        let ticket = queue.push(0, Incoming::Ready(Work::Purge));
        wake.notify_one();
        ticket.generation
    }

    pub fn release(&self, generation: u64) {
        let (lock, wake) = &*self.shared;
        lock.lock().unwrap().released = generation;
        wake.notify_all();
    }

    pub fn page(&self, after: Row, generation: u64) {
        let (lock, wake) = &*self.shared;
        let mut queue = lock.lock().unwrap();
        if queue.generation == generation {
            queue.push(0, Incoming::Ready(Work::Page(after)));
            wake.notify_one();
        }
    }

    pub fn configure(&self, policy: Policy, startup: bool) {
        let (lock, wake) = &*self.shared;
        let mut queue = lock.lock().unwrap();
        if let Some(Job {
            kind:
                Incoming::Ready(Work::Policy {
                    policy: previous,
                    startup: false,
                }),
            ..
        }) = queue.messages.back_mut()
        {
            *previous = policy;
        } else {
            queue.push(0, Incoming::Ready(Work::Policy { policy, startup }));
            wake.notify_one();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let (lock, wake) = &*self.shared;
        lock.lock().unwrap().closing = true;
        wake.notify_all();
        if let Some((prepare, writer)) = self.threads.take() {
            let _ = prepare.join();
            let _ = writer.join();
        }
    }
}

fn pop_wait(shared: &Shared) -> std::sync::MutexGuard<'_, Queue> {
    let (lock, wake) = &**shared;
    wake.wait_while(lock.lock().unwrap(), |q| {
        q.messages.is_empty() && !q.closing
    })
    .unwrap()
}

struct Writer<F> {
    shared: Shared,
    path: Option<PathBuf>,
    policy: Policy,
    store: Option<Store>,
    mapped: BTreeMap<u64, (Row, Ticket)>,
    recovered: std::collections::BTreeSet<Row>,
    recovery_watermark: Row,
    erase_retry: BTreeMap<u64, Ticket>,
    log: Sink,
    failed: bool,
    emit: F,
}

impl<F: FnMut(ResultEvent)> Writer<F> {
    fn start(&mut self) {
        if self.policy.saving {
            if self.open(true) && self.retention() {
                self.recovery_watermark = self.store.as_ref().map_or(0, Store::high_watermark);
                self.page(0, 0);
            } else {
                (self.emit)(ResultEvent::Page {
                    generation: 0,
                    rows: Vec::new(),
                    complete: true,
                });
            }
        } else if self.policy.limits.is_some() && self.open(false) {
            self.retention();
        }
    }

    fn open(&mut self, create: bool) -> bool {
        if self.store.is_some() {
            return true;
        }
        let result = self.path.as_deref().map_or_else(
            || {
                if create {
                    Err(rusqlite::Error::InvalidQuery)
                } else {
                    Ok(None)
                }
            },
            |path| Store::open(path, create),
        );
        match result {
            Ok(store) => {
                self.store = store;
                self.health(true);
                true
            }
            Err(_) => {
                self.health(false);
                false
            }
        }
    }

    fn health(&mut self, ok: bool) {
        if !ok {
            self.log.report(Event::Failure(Fault::Storage));
        } else if self.failed {
            self.log.report(Event::Recovered(Fault::Storage));
        }
        self.failed = !ok;
    }

    fn maintenance(&mut self) {
        for (life, ticket) in std::mem::take(&mut self.erase_retry) {
            self.erase(life, ticket);
        }
        self.retention();
    }

    fn retention(&mut self) -> bool {
        let Some(limits) = self.policy.limits else {
            return true;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut total = 0u64;
        let ok = loop {
            let Some(store) = self.store.as_mut() else {
                return true;
            };
            let live = self.mapped.values().map(|(row, _)| *row).collect();
            match store.retain(limits, now, &live) {
                Ok(rows) if rows.is_empty() => break true,
                Ok(rows) => {
                    total += rows.len() as u64;
                    self.removed(rows);
                }
                Err(_) => break false,
            }
        };
        self.health(ok);
        if total > 0 {
            self.log.report(Event::Retention(total));
        }
        ok
    }

    fn removed(&mut self, mut rows: Vec<Row>) {
        rows.sort_unstable();
        for row in &rows {
            self.recovered.remove(row);
        }
        let mut queue = self.shared.0.lock().unwrap();
        self.mapped.retain(|life, (row, ticket)| {
            if rows.binary_search(row).is_ok() {
                queue.retire(*life, *self.erase_retry.get(life).unwrap_or(ticket));
                self.erase_retry.remove(life);
                false
            } else {
                true
            }
        });
        drop(queue);
        (self.emit)(ResultEvent::Removed(rows));
    }

    fn page(&mut self, generation: u64, after: Row) {
        if generation != self.shared.0.lock().unwrap().generation {
            return;
        }
        let result = self.store.as_ref().map_or(Ok(Vec::new()), |store| {
            store.page(after, self.recovery_watermark)
        });
        self.health(result.is_ok());
        let rows = result.unwrap_or_default();
        let complete = rows.is_empty();
        self.recovered.extend(rows.iter().map(|row| row.row));
        (self.emit)(ResultEvent::Page {
            generation,
            rows,
            complete,
        });
    }

    fn erase(&mut self, life: u64, ticket: Ticket) {
        if let Some((row, _)) = self.mapped.get(&life).copied() {
            let Some(store) = self.store.as_mut() else {
                return;
            };
            let ok = store.delete(row).is_ok() || matches!(store.contains(row), Ok(false));
            self.health(ok);
            if !ok {
                self.erase_retry.insert(life, ticket);
                return;
            }
            self.mapped.remove(&life);
        }
        self.shared.0.lock().unwrap().retire(life, ticket);
    }

    fn purge(&mut self, generation: u64) {
        let count = if self.open(false) {
            self.store
                .as_mut()
                .map_or(Some(0), |store| store.purge().ok())
        } else {
            None
        };
        self.health(count.is_some());
        if count.is_some() {
            self.mapped.clear();
            self.recovered.clear();
            self.erase_retry.clear();
            self.shared
                .0
                .lock()
                .unwrap()
                .tracked
                .retain(|_, ticket| ticket.generation >= generation);
        } else if let Some(store) = self.store.as_ref() {
            // A failed commit may leave uncertain state. Read what actually
            // survived and never automatically issue another purge.
            let removed: Vec<_> = self
                .mapped
                .values()
                .map(|(row, _)| *row)
                .chain(self.recovered.iter().copied())
                .filter(|row| matches!(store.contains(*row), Ok(false)))
                .collect();
            if !removed.is_empty() {
                self.removed(removed);
            }
        }
        (self.emit)(ResultEvent::Purged { generation, count });
        let (lock, wake) = &*self.shared;
        drop(
            wake.wait_while(lock.lock().unwrap(), |q| {
                q.released < generation && !q.closing
            })
            .unwrap(),
        );
    }

    fn apply(&mut self, job: Job<Work>) {
        let Job { ticket, life, kind } = job;
        match kind {
            Work::Save(record) => {
                let old = self.mapped.get(&life).map(|(row, _)| *row);
                let mut saved = false;
                let mut possible = old;
                if self.policy.saving && self.open(true) {
                    if let Some(store) = self.store.as_mut() {
                        if let Ok(row) = store.reserve_row(old) {
                            saved = store.save(row, record).is_ok();
                            // Reconcile after an error and retain the invalidation
                            // obligation if the connection cannot read the row.
                            possible =
                                (saved || !matches!(store.contains(row), Ok(false))).then_some(row);
                        }
                    }
                }
                self.health(saved);
                if let Some(row) = possible {
                    self.mapped.insert(life, (row, ticket));
                } else {
                    self.mapped.remove(&life);
                    self.shared.0.lock().unwrap().retire(life, ticket);
                }
                (self.emit)(ResultEvent::Saved {
                    life,
                    serial: ticket.serial,
                    saved,
                });
                if saved {
                    self.erase_retry.remove(&life);
                    self.retention();
                }
            }
            Work::Erase => {
                self.erase_retry.remove(&life);
                self.erase(life, ticket);
            }
            Work::Delete(row) => {
                let ok = self.store.as_mut().is_some_and(|store| {
                    store.delete(row).is_ok() || matches!(store.contains(row), Ok(false))
                });
                self.health(ok);
                if ok {
                    self.removed(vec![row]);
                }
            }
            Work::DeleteThrough(through) => {
                let through = through.min(self.recovery_watermark);
                let ok = self
                    .store
                    .as_mut()
                    .is_some_and(|store| store.delete_through(through).is_ok());
                self.health(ok);
                if ok {
                    self.removed(self.recovered.range(..=through).copied().collect());
                }
            }
            Work::Purge => self.purge(ticket.generation),
            Work::Page(after) => self.page(ticket.generation, after),
            Work::Policy { policy, startup } => {
                self.policy = policy;
                if startup {
                    self.start();
                } else if policy.saving || policy.limits.is_some() {
                    self.open(policy.saving);
                    self.retention();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
