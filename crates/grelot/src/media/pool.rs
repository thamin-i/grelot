use super::{
    CHILDREN, Failure, INPUT, Result, WAITING,
    files::{self, SourceKey},
    linux,
    sources::{Catalog, Choice, SoundSource, Sounds, Source},
    wire::{ImageSpec, Kind, Media, READY, Request},
};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub type Cancel = Arc<AtomicBool>;
pub fn cancel(token: &Cancel) {
    token.store(true, Ordering::Release);
}
fn cancelled(token: &Cancel) -> bool {
    token.load(Ordering::Acquire)
}

pub enum Task {
    Image {
        sources: Vec<Source>,
        spec: ImageSpec,
    },
    Sound(Sounds),
}

pub struct Completion {
    pub result: Result<Option<(Media, Option<SourceKey>)>>,
    _lease: Lease,
}

struct Job {
    task: Task,
    cancel: Cancel,
    finish: Box<dyn FnOnce(Completion) + Send>,
}
#[derive(Default)]
struct Queue {
    waiting: VecDeque<Job>,
    active: Vec<Cancel>,
    closed: bool,
}
type Shared = (Mutex<Queue>, Condvar);

struct Lease {
    shared: Arc<Shared>,
    token: Cancel,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut q = self.shared.0.lock().unwrap();
        q.active.retain(|token| !Arc::ptr_eq(token, &self.token));
        self.shared.1.notify_one();
    }
}

pub struct Pool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}
impl Pool {
    pub fn new() -> io::Result<Self> {
        let catalog = Arc::new(Catalog::from_environment());
        let mut pool = Self {
            shared: Arc::new(Shared::default()),
            workers: Vec::new(),
        };
        for _ in 0..CHILDREN {
            let (shared, catalog) = (pool.shared.clone(), catalog.clone());
            pool.workers
                .push(
                    thread::Builder::new()
                        .name("grelot-media".into())
                        .spawn(move || {
                            // Resolve the running executable in the forked child,
                            // even after a package replaces the installed path.
                            worker(shared, &catalog, Path::new("/proc/self/exe"));
                        })?,
                );
        }
        Ok(pool)
    }

    pub fn submit(
        &self,
        task: Task,
        finish: impl FnOnce(Completion) + Send + 'static,
    ) -> Option<Cancel> {
        let mut q = self.shared.0.lock().unwrap();
        q.waiting.retain(|job| !cancelled(&job.cancel));
        if q.waiting.len() >= WAITING || q.closed {
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        // Jobs are submitted only for visible revisions. Keep audio latency
        // down without giving it a separate child or staging allowance.
        let position = match task {
            Task::Sound(_) => q
                .waiting
                .iter()
                .position(|job| matches!(job.task, Task::Image { .. }))
                .unwrap_or(q.waiting.len()),
            Task::Image { .. } => q.waiting.len(),
        };
        q.waiting.insert(
            position,
            Job {
                task,
                cancel: cancel.clone(),
                finish: Box::new(finish),
            },
        );
        self.shared.1.notify_one();
        Some(cancel)
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        {
            let mut q = self.shared.0.lock().unwrap();
            q.closed = true;
            q.waiting.clear();
            for token in &q.active {
                cancel(token);
            }
            self.shared.1.notify_all();
        }
        for thread in self.workers.drain(..) {
            let _ = thread.join();
        }
    }
}

fn worker(shared: Arc<Shared>, catalog: &Catalog, exe: &Path) {
    loop {
        let job = {
            let mut q = shared.0.lock().unwrap();
            loop {
                if q.closed {
                    return;
                }
                if q.active.len() < CHILDREN {
                    if let Some(job) = q.waiting.pop_front() {
                        if cancelled(&job.cancel) {
                            continue;
                        }
                        q.active.push(job.cancel.clone());
                        break job;
                    }
                }
                q = shared.1.wait(q).unwrap();
            }
        };
        let lease = Lease {
            shared: shared.clone(),
            token: job.cancel.clone(),
        };
        let result = run(job.task, catalog, exe, &job.cancel);
        (job.finish)(Completion {
            result,
            _lease: lease,
        });
    }
}

fn run(
    task: Task,
    catalog: &Catalog,
    exe: &Path,
    token: &Cancel,
) -> Result<Option<(Media, Option<SourceKey>)>> {
    match task {
        Task::Image { sources, spec } => {
            for mut source in sources {
                if cancelled(token) {
                    return Err(Failure::Cancelled);
                }
                if let Source::Desktop(name) = source {
                    let Some(resolved) = catalog.desktop_icon(&name) else {
                        continue;
                    };
                    source = resolved;
                }
                let paths = match source {
                    Source::Raw(raw) => {
                        if let Ok(pixels) = raw.pixels(spec) {
                            return Ok(Some((Media::Image(pixels), None)));
                        }
                        continue;
                    }
                    Source::Local(path) => vec![path],
                    Source::Theme(name) => catalog.icons(&name, spec.width, 1),
                    Source::Desktop(_) => continue,
                };
                if let Some(result) = try_paths(paths, Kind::Image(spec), exe, token)? {
                    return Ok(Some(result));
                }
            }
        }
        Task::Sound(plan) => {
            for source in plan.sources {
                if cancelled(token) {
                    return Err(Failure::Cancelled);
                }
                let choices = match source {
                    SoundSource::File(path) => vec![Choice::File(path)],
                    SoundSource::Event(event) => catalog.sounds(&event, plan.profile),
                };
                for choice in choices {
                    let Choice::File(path) = choice else {
                        return Ok(None);
                    };
                    if let Some(result) = try_paths([path], Kind::Sound, exe, token)? {
                        return Ok(Some(result));
                    }
                }
            }
        }
    }
    Ok(None)
}
fn try_paths(
    paths: impl IntoIterator<Item = PathBuf>,
    kind: Kind,
    exe: &Path,
    token: &Cancel,
) -> Result<Option<(Media, Option<SourceKey>)>> {
    for path in paths {
        if cancelled(token) {
            return Err(Failure::Cancelled);
        }
        let Ok((bytes, key)) = files::read(&path, INPUT) else {
            continue;
        };
        match decode(exe, kind, bytes, token) {
            Ok(media) => return Ok(Some((media, Some(key)))),
            Err(Failure::Cancelled) => return Err(Failure::Cancelled),
            Err(_) => {}
        }
    }
    Ok(None)
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Timed<'a, T> {
    pipe: T,
    token: &'a Cancel,
    deadline: Instant,
}
impl<T> Timed<'_, T> {
    fn transfer<U>(&mut self, mut attempt: impl FnMut(&mut T) -> io::Result<U>) -> io::Result<U> {
        loop {
            if cancelled(self.token) || Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match attempt(&mut self.pipe) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                other => return other,
            }
        }
    }
}
impl<T: Read> Read for Timed<'_, T> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.transfer(|p| p.read(b))
    }
}
impl<T: Write> Write for Timed<'_, T> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.transfer(|p| p.write(b))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.transfer(Write::flush)
    }
}
fn decode(exe: &Path, kind: Kind, bytes: Vec<u8>, token: &Cancel) -> Result<Media> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = |other| {
        if cancelled(token) {
            Failure::Cancelled
        } else if Instant::now() >= deadline {
            Failure::Timeout
        } else {
            other
        }
    };
    let mut child = Running(
        Command::new(exe)
            .arg("--decode-media-v1")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failure::Setup)?,
    );
    let input = child.0.stdin.take().ok_or(Failure::Setup)?;
    let output = child.0.stdout.take().ok_or(Failure::Setup)?;
    linux::nonblocking(&input)?;
    linux::nonblocking(&output)?;
    let mut input = Timed {
        pipe: input,
        token,
        deadline,
    };
    let mut output = Timed {
        pipe: output,
        token,
        deadline,
    };
    let mut greeting = [0; READY.len()];
    output
        .read_exact(&mut greeting)
        .map_err(|_| status(Failure::Reply))?;
    if greeting != READY {
        return Err(Failure::Reply);
    }
    let header = Request {
        kind,
        bytes: bytes.len() as u32,
    }
    .encode();
    input
        .write_all(&header)
        .and_then(|_| input.write_all(&bytes))
        .map_err(|_| status(Failure::Reply))?;
    drop(input);
    drop(bytes);
    let media = Media::read(&mut output, kind).map_err(status)?;
    if output.read(&mut [0]).map_err(|_| status(Failure::Reply))? != 0 {
        return Err(Failure::Reply);
    }
    loop {
        match child.0.try_wait().map_err(|_| Failure::Reply)? {
            Some(exit) if exit.success() => return Ok(media),
            Some(_) => return Err(Failure::Reply),
            None => {
                let failure = status(Failure::Reply);
                if failure != Failure::Reply {
                    return Err(failure);
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

// Each of the two leases permits one input and one reply up to 8 MiB each.
// A queued completion keeps its lease until the service adopts or drops it.
const _: () = assert!(CHILDREN * (INPUT + super::IMAGE_BYTES) <= super::STAGING);

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, sync::mpsc};

    #[test]
    fn decoder_deadline_reaps_setup_failure_crash_and_bad_reply() {
        let scratch =
            std::env::temp_dir().join(format!("grelot-child-probe-{}", std::process::id()));
        fs::create_dir(&scratch).unwrap();
        let executable = scratch.join("fixture");
        let pidfile = scratch.join("pid");
        let token = Cancel::default();
        assert_eq!(
            decode(&executable, Kind::Sound, vec![1], &token).err(),
            Some(Failure::Setup)
        );
        for (body, expected) in [
            ("kill -KILL $$", Failure::Reply),
            ("printf 'GRL0RDY0'; cat >/dev/null", Failure::Reply),
            ("printf 'GRL1RDY0GRL1short'", Failure::Reply),
            ("exec /bin/sleep 8", Failure::Timeout),
        ] {
            fs::write(
                &executable,
                format!(
                    "#!/bin/sh\nprintf '%s' $$ > '{}'\n{body}\n",
                    pidfile.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                decode(&executable, Kind::Sound, vec![1], &token).err(),
                Some(expected)
            );
            let pid = fs::read_to_string(&pidfile).unwrap();
            assert!(!Path::new("/proc").join(pid).exists());
        }
        fs::remove_dir_all(scratch).unwrap();
        println!("M06 decoder setup/crash/short reply/2s deadline verified; children reaped");
    }

    #[test]
    fn mixed_waiting_jobs_and_results_share_two_staging_leases() {
        let pool = Pool::new().unwrap();
        let (send, receive) = mpsc::channel();
        let image = || Task::Image {
            sources: Vec::new(),
            spec: ImageSpec {
                width: 32,
                height: 32,
                multi: true,
            },
        };
        let sound = || Task::Sound(Sounds::default());
        let submit = |task| {
            let tx = send.clone();
            pool.submit(task, move |result| {
                tx.send(result).unwrap();
            })
        };
        submit(image()).unwrap();
        submit(sound()).unwrap();
        let first = receive.recv_timeout(Duration::from_secs(2)).unwrap();
        let second = receive.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut queued = Vec::new();
        for n in 0..WAITING {
            queued.push(submit(if n % 2 == 0 { image() } else { sound() }).unwrap());
        }
        assert!(submit(image()).is_none());
        assert!(receive.try_recv().is_err());
        cancel(&queued[0]);
        submit(sound()).unwrap();
        {
            let state = pool.shared.0.lock().unwrap();
            assert_eq!(state.waiting.len(), WAITING);
            assert_eq!(state.active.len(), CHILDREN);
        }
        drop(first);
        drop(second);
        for _ in 0..WAITING {
            drop(receive.recv_timeout(Duration::from_secs(2)).unwrap());
        }
        submit(image()).unwrap();
        drop(receive.recv_timeout(Duration::from_secs(2)).unwrap());
        println!(
            "M06 mixed jobs peak active={CHILDREN} metadata_waiting={WAITING} staging_allowance={}",
            super::super::STAGING
        );
    }
}
