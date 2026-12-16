use super::*;
use grelot_core::{Effect, Engine, Event as CoreEvent, OutputInfo, Outputs, Settings as Lifecycle};
use rusqlite::{ErrorCode, params};
use std::{
    collections::BTreeSet,
    fs, io,
    os::unix::fs::DirBuilderExt,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "grelot-storage-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> PathBuf {
        self.0.join("grelot/pending.sqlite3")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn record(summary: &str, timestamp: u64) -> Record {
    Record {
        app: "fixture".into(),
        summary: summary.into(),
        body: "visible".into(),
        timestamp,
        urgency: Urgency::Normal,
        category: Some("example".into()),
    }
}

fn open(path: &Path) -> Store {
    Store::open(path, true).unwrap().unwrap()
}

fn write(store: &mut Store, existing: Option<Row>, record: Record) -> rusqlite::Result<Row> {
    let row = store.reserve_row(existing)?;
    store.save(row, record)?;
    Ok(row)
}

fn summary(store: &Store) -> Vec<String> {
    store
        .page(0, store.high_watermark())
        .unwrap()
        .into_iter()
        .map(|row| row.summary)
        .collect()
}

#[test]
fn pragma_contract_disk_full_rollback_and_successful_reopen() {
    let dir = Fixture::new();
    let path = dir.path();
    let mut store = open(&path);
    let read = |key| {
        store
            .connection
            .pragma_query_value(None, key, |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(
        (
            read("synchronous"),
            read("secure_delete"),
            read("user_version")
        ),
        (3, 1, 1)
    );
    let pages = read("page_count");
    let row = write(&mut store, None, record("committed revision", 42)).unwrap();
    store
        .connection
        .pragma_update(None, "max_page_count", pages)
        .unwrap();
    let mut replacement = record("attempted revision", 42);
    replacement.body = "x".repeat(512 * 1024);
    let failure = write(&mut store, Some(row), replacement).unwrap_err();
    assert_eq!(failure.sqlite_error_code(), Some(ErrorCode::DiskFull));
    assert_eq!(summary(&store), ["committed revision"]);
    drop(store);
    let mut store = open(&path);
    assert_eq!(summary(&store), ["committed revision"]);
    assert_eq!(store.purge().unwrap(), 1);
    assert!(summary(&open(&path)).is_empty());
}

#[test]
fn failed_migration_preserves_version_and_interrupted_transaction_rolls_back() {
    let dir = Fixture::new();
    let path = dir.path();
    assert!(files::prepare(&path, true).unwrap());
    let mut db = rusqlite::Connection::open(&path).unwrap();
    db.pragma_update(None, "query_only", true).unwrap();
    assert!(Store::migrate(&mut db).is_err());
    db.pragma_update(None, "query_only", false).unwrap();
    {
        let interrupted = db.transaction().unwrap();
        interrupted.execute(database::TABLE, []).unwrap();
        interrupted.pragma_update(None, "user_version", 1).unwrap();
    }
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(db);
    let mut store = open(&path);
    assert!(summary(&store).is_empty());
    assert_eq!(store.purge().unwrap(), 0);
}

#[test]
fn retention_respects_inclusive_age_count_order_and_independent_zeroes() {
    let dir = Fixture::new();
    let mut store = open(&dir.path());
    let now = 3_000_000;
    let cutoff = now - 168 * 3600;
    let expired = write(&mut store, None, record("at boundary", cutoff)).unwrap();
    let before = write(&mut store, None, record("one second younger", cutoff + 1)).unwrap();
    let new = write(&mut store, None, record("newer recovered", now)).unwrap();
    let live_one = write(&mut store, None, record("oldest live", cutoff + 2)).unwrap();
    let live_two = write(&mut store, None, record("same timestamp live", cutoff + 2)).unwrap();
    let live = BTreeSet::from([live_one, live_two]);
    assert_eq!(
        store
            .retain(
                Limits {
                    hours: 168,
                    count: 4
                },
                now,
                &live
            )
            .unwrap(),
        [expired]
    );
    assert_eq!(
        store
            .retain(Limits { hours: 0, count: 3 }, now, &live)
            .unwrap(),
        [before]
    );
    assert_eq!(
        store
            .retain(
                Limits {
                    hours: 168,
                    count: 0
                },
                now,
                &live
            )
            .unwrap(),
        Vec::<Row>::new()
    );
    assert_eq!(
        store
            .retain(Limits { hours: 0, count: 1 }, now, &live)
            .unwrap(),
        [new, live_one]
    );
    assert_eq!(summary(&store), ["same timestamp live"]);

    store.purge().unwrap();
    let tx = store.connection.transaction().unwrap();
    for index in 1..=1001i64 {
        tx.execute(
            "INSERT INTO pending VALUES(?1,'fixture','summary','body',?2,1,NULL)",
            params![index, now as i64],
        )
        .unwrap();
        if index == 1000 {
            assert_eq!(
                tx.query_row("SELECT count(*) FROM pending", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                1000
            );
        }
    }
    tx.commit().unwrap();
    assert_eq!(
        store
            .retain(
                Limits {
                    hours: 168,
                    count: 1000
                },
                now,
                &BTreeSet::new()
            )
            .unwrap(),
        [1]
    );
    assert_eq!(
        store
            .retain(Limits { hours: 0, count: 0 }, now, &BTreeSet::new())
            .unwrap(),
        Vec::<Row>::new()
    );
}

fn step(worker: &Worker, engine: &mut Engine, event: CoreEvent) {
    for effect in engine.step(0, event) {
        match effect {
            Effect::Save {
                job,
                original_timestamp,
                lifetime,
            } => {
                let item = engine.item(job.revision.id).unwrap();
                assert!(
                    worker
                        .save(lifetime, item.notice(), original_timestamp)
                        .is_some()
                );
            }
            Effect::InvalidateSaved(life) => worker.erase(life),
            _ => {}
        }
    }
}

fn enabled(value: bool, max_age_hours: u64) -> (Policy, Lifecycle) {
    let file = format!("pending.persistent={value}\npending.max_age_hours={max_age_hours}");
    let settings = grelot_config::validate(Path::new("config.toml"), &file)
        .unwrap()
        .settings;
    (
        Policy::from_settings(&settings, true),
        Lifecycle {
            persistent: value,
            ..Lifecycle::default()
        },
    )
}

fn notice(summary: &str) -> Notice {
    Notice {
        app_name: "test".into(),
        summary: summary.into(),
        body: "test body".into(),
        category: None,
        tag: None,
        actions: Vec::new(),
        urgency: Urgency::Normal,
        resident: false,
        transient: false,
        timeout: 0,
        output: 0,
        image: None,
        adapter_bytes: 0,
        raw_image_bytes: 0,
    }
}

fn notify(id: Option<grelot_core::Id>, summary: &str, timestamp: u64) -> CoreEvent {
    CoreEvent::Notify {
        request: 1,
        sender: 1,
        replaces: id,
        notice: notice(summary),
        wall_timestamp: timestamp,
    }
}

fn next_save(receiver: &mpsc::Receiver<ResultEvent>) {
    loop {
        if let ResultEvent::Saved { saved, .. } =
            receiver.recv_timeout(Duration::from_secs(3)).unwrap()
        {
            assert!(saved);
            return;
        }
    }
}

#[test]
fn disabled_policy_preserves_unchanged_and_applies_retention_then_resumes_saves() {
    let dir = Fixture::new();
    let path = dir.path();
    let (active, lifecycle) = enabled(true, 0);
    let writer = crate::diagnostics::Writer::start(io::sink(), false);
    let (emit, result) = mpsc::channel();
    let worker = Worker::spawn(
        Some(path.clone()),
        str::to_owned,
        writer.sink.clone(),
        move |event| {
            emit.send(event).unwrap();
        },
    );
    worker.configure(active, true);
    let mut engine = Engine::new(
        lifecycle,
        Outputs {
            active: BTreeMap::from([(
                0,
                OutputInfo {
                    slots: 5,
                    fullscreen: false,
                },
            )]),
            focused: None,
            fallback: Some(0),
        },
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for (title, timestamp) in [
        ("closed", now),
        ("replaced", now),
        ("unchanged", now),
        ("expired", 9),
    ] {
        step(&worker, &mut engine, notify(None, title, timestamp));
        next_save(&result);
    }
    let ids: BTreeMap<_, _> = engine
        .items()
        .map(|i| (i.notice().summary.clone(), i.revision().id))
        .collect();
    let (disabled, lifecycle) = enabled(false, 168);
    worker.configure(disabled, false);
    step(&worker, &mut engine, CoreEvent::Settings(lifecycle));
    step(
        &worker,
        &mut engine,
        CoreEvent::Close {
            request: 1,
            sender: 1,
            id: ids["closed"],
        },
    );
    step(
        &worker,
        &mut engine,
        notify(Some(ids["replaced"]), "new but disabled", now),
    );
    let (active, lifecycle) = enabled(true, 168);
    worker.configure(active, false);
    step(&worker, &mut engine, CoreEvent::Settings(lifecycle));
    step(
        &worker,
        &mut engine,
        notify(None, "eligible after enabling", now),
    );
    next_save(&result);
    drop(worker);
    assert_eq!(
        summary(&open(&path)),
        ["unchanged", "eligible after enabling"]
    );
    assert!(
        !result
            .try_iter()
            .any(|e| matches!(e, ResultEvent::Page { .. }))
    );
    assert!(writer.shutdown());
}

#[test]
fn purge_barrier_keeps_post_cutoff_revision_and_cancels_stale_recovery_pages() {
    let dir = Fixture::new();
    let path = dir.path();
    let mut initial = open(&path);
    for seed in 0..45 {
        write(&mut initial, None, record(&format!("prior {seed}"), 42)).unwrap();
    }
    drop(initial);
    let (active, _) = enabled(true, 0);
    let writer = crate::diagnostics::Writer::start(io::sink(), false);
    let (emit, result) = mpsc::channel();
    let worker = Worker::spawn(
        Some(path.clone()),
        str::to_owned,
        writer.sink.clone(),
        move |event| {
            emit.send(event).unwrap();
        },
    );
    worker.configure(active, true);
    let ResultEvent::Page {
        rows,
        complete: false,
        generation: 0,
    } = result.recv_timeout(Duration::from_secs(3)).unwrap()
    else {
        panic!("first page missing")
    };
    assert_eq!(rows.len(), 32);
    let before = notice("before");
    worker.save(1, &before, 42).unwrap();
    let generation = worker.purge();
    worker.page(rows.last().unwrap().row, 0);
    let after = notice("later");
    worker.save(1, &after, 42).unwrap();
    loop {
        match result.recv_timeout(Duration::from_secs(3)).unwrap() {
            ResultEvent::Purged {
                generation: got,
                count,
            } => {
                assert_eq!((got, count), (generation, Some(46)));
                break;
            }
            ResultEvent::Page { .. } => panic!("stale page"),
            _ => {}
        }
    }
    assert!(summary(&open(&path)).is_empty());
    worker.release(generation);
    next_save(&result);
    drop(worker);
    assert_eq!(summary(&open(&path)), ["later"]);
    assert!(writer.shutdown());
}

#[test]
fn repeated_invalidation_has_one_reserved_queue_entry_per_lifetime_and_cutoff() {
    let mut queue = Queue::default();
    for generation in 0..=1 {
        queue.generation = generation;
        for _ in 0..128 {
            let item = record("queued revision", 42);
            queue.saves += 1;
            queue.bytes += item.bytes();
            queue.push(1, Incoming::Filter(item));
            queue.erase(1);
        }
        assert_eq!(queue.messages.len(), generation as usize + 1);
    }
    assert_eq!(queue.saves, 0);
    assert_eq!(queue.bytes, 0);
    assert!(
        queue
            .messages
            .iter()
            .all(|job| matches!(job.kind, Incoming::Ready(Work::Erase)))
    );
}

#[test]
fn m11_purge_queues_behind_open_write_and_discards_older_pending_page() {
    let dir = Fixture::new();
    let path = dir.path();
    let mut store = open(&path);
    for seed in 0..65 {
        write(&mut store, None, record(&format!("existing {seed}"), 42)).unwrap();
    }
    drop(store);
    let diagnostics = crate::diagnostics::Writer::start(io::sink(), false);
    let (send, receive) = mpsc::channel();
    let worker = Worker::spawn(
        Some(path.clone()),
        str::to_owned,
        diagnostics.sink.clone(),
        move |event| send.send(event).unwrap(),
    );
    worker.configure(enabled(true, 0).0, true);
    let ResultEvent::Page {
        rows,
        complete: false,
        generation: 0,
    } = receive.recv_timeout(Duration::from_secs(3)).unwrap()
    else {
        panic!("initial recovery page missing");
    };
    assert_eq!(rows.len(), 32);

    let reader = rusqlite::Connection::open(&path).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let old_count: i64 = reader
        .query_row("SELECT COUNT(*) FROM pending", [], |row| row.get(0))
        .unwrap();
    assert_eq!(old_count, 65);
    assert!(worker.save(1, &notice("pre-cutoff write"), 42).is_some());
    let journal = path.with_file_name("pending.sqlite3-journal");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !journal.exists() {
        assert!(
            Instant::now() < deadline,
            "save never entered its transaction"
        );
        thread::sleep(Duration::from_millis(1));
    }
    worker.page(rows.last().unwrap().row, 0);
    let generation = worker.purge();
    assert!(
        worker
            .save(2, &notice("post-cutoff revision"), 42)
            .is_some()
    );
    assert!(
        receive.try_recv().is_err(),
        "transaction still holds the write"
    );
    reader.execute_batch("COMMIT").unwrap();
    drop(reader);

    loop {
        match receive.recv_timeout(Duration::from_secs(3)).unwrap() {
            ResultEvent::Purged {
                generation: got,
                count,
            } => {
                assert_eq!((got, count), (generation, Some(66)));
                break;
            }
            ResultEvent::Page { .. } => panic!("discarded page escaped its generation"),
            _ => {}
        }
    }
    assert!(summary(&open(&path)).is_empty());
    assert!(
        receive.try_recv().is_err(),
        "later write waits for purge release"
    );
    worker.release(generation);
    next_save(&receive);
    drop(worker);
    assert_eq!(summary(&open(&path)), ["post-cutoff revision"]);
    assert!(diagnostics.shutdown());
    println!(
        "M11 PURGE: open pre-cutoff write, queued older page, 66 removed, post-cutoff save survived reopen"
    );
}
