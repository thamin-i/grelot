//! Optional supplement to X11 discovery. This client only subscribes and reads.
use super::{
    Input, Stop,
    channel::Port,
    geometry::{Desktop, Rect},
};
use grelot_core::Output;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAGIC: &[u8; 6] = b"i3-ipc";
const WORKSPACES: u32 = 1;
const SUBSCRIBE: u32 = 2;
const TREE: u32 = 4;
const EVENT: u32 = 1 << 31;
const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
const IO_WAIT: Duration = Duration::from_millis(160);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Rule {
    output: String,
    rect: Rect,
    global: bool,
    clients: BTreeSet<u32>,
}

pub(super) fn affected(desktop: &Desktop, rules: &[Rule]) -> BTreeSet<Output> {
    let rules = rules.iter().filter(|rule| {
        rule.clients
            .iter()
            .any(|id| !desktop.own_windows.contains(id))
    });
    let mut result = BTreeSet::new();
    for rule in rules {
        if rule.global {
            return desktop.monitors.iter().map(|m| m.id).collect();
        }
        let named = desktop
            .monitors
            .iter()
            .find(|monitor| monitor.names.contains(&rule.output));
        let monitor = named.or_else(|| {
            desktop
                .monitors
                .iter()
                .filter_map(|m| m.rect.overlap(rule.rect).map(|rect| (m, rect.area())))
                .max_by_key(|(_, area)| *area)
                .map(|(m, _)| m)
        });
        result.extend(monitor.map(|m| m.id));
    }
    result
}

#[derive(Clone, Default)]
struct Target {
    epoch: u64,
    path: Option<PathBuf>,
}
pub(super) struct Watcher {
    target: Arc<Mutex<Target>>,
    worker: Option<JoinHandle<()>>,
    stopping: Arc<std::sync::atomic::AtomicBool>,
}

impl Watcher {
    pub fn new(port: Port<Input>, stop: Stop) -> Self {
        let target = Arc::new(Mutex::new(Target::default()));
        let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker = thread::Builder::new()
            .name("grelot-i3".into())
            .spawn({
                let target = target.clone();
                let stopping = stopping.clone();
                move || {
                    run(&target, &port, || {
                        stop.requested() || stopping.load(std::sync::atomic::Ordering::Acquire)
                    })
                }
            })
            .ok();
        Self {
            target,
            worker,
            stopping,
        }
    }

    pub fn epoch(&self) -> u64 {
        self.target.lock().unwrap().epoch
    }

    pub fn set_path(&mut self, path: Option<PathBuf>) {
        let mut target = self.target.lock().unwrap();
        if target.path != path {
            target.epoch += 1;
            target.path = path;
            if let Some(worker) = &self.worker {
                worker.thread().unpark();
            }
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn run(target: &Mutex<Target>, port: &Port<Input>, stopped: impl Fn() -> bool) {
    let mut interval = IO_WAIT;
    let mut generation = 0;
    while !stopped() {
        let selected = target.lock().unwrap().clone();
        if generation != selected.epoch {
            generation = selected.epoch;
            interval = IO_WAIT;
        }
        if let Some(path) = selected.path {
            let current = || !stopped() && target.lock().unwrap().epoch == generation;
            let mut last = Vec::new();
            let mut connected = false;
            let _ = connect(&path).and_then(|stream| {
                read_session(stream, current, |rules| {
                    connected = true;
                    if last != rules && publish(port, generation, rules.clone(), current) {
                        last = rules;
                    }
                })
            });
            if !last.is_empty() {
                publish(port, generation, Vec::new(), current);
            }
            if connected {
                interval = IO_WAIT;
            }
        }
        thread::park_timeout(interval);
        interval = (interval * 2).min(Duration::from_secs(2));
    }
}

fn publish(port: &Port<Input>, epoch: u64, rules: Vec<Rule>, current: impl Fn() -> bool) -> bool {
    while current() {
        if let Some(slot) = port.reserve(true) {
            return slot.send(Input::I3 { epoch, rules });
        }
        thread::sleep(Duration::from_millis(4));
    }
    false
}

#[allow(unsafe_code)]
fn connect(path: &Path) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: sockaddr_un consists of integer and byte-array fields.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= address.sun_path.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (field, byte) in address.sun_path.iter_mut().zip(bytes) {
        *field = *byte as libc::c_char;
    }
    // SAFETY: socket returns a fresh descriptor or -1.
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: raw is valid and ownership transfers to OwnedFd.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let length =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    // SAFETY: address covers length bytes and both remain valid during connect.
    if unsafe { libc::connect(raw, (&address as *const libc::sockaddr_un).cast(), length) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IO_WAIT))?;
    stream.set_write_timeout(Some(IO_WAIT))?;
    Ok(stream)
}

fn send(stream: &mut UnixStream, kind: u32, payload: &[u8]) -> io::Result<()> {
    debug_assert!(matches!(kind, SUBSCRIBE | WORKSPACES | TREE));
    let mut header = [0; 14];
    header[..6].copy_from_slice(MAGIC);
    header[6..10].copy_from_slice(&(payload.len() as u32).to_ne_bytes());
    header[10..].copy_from_slice(&kind.to_ne_bytes());
    stream.write_all(&header)?;
    stream.write_all(payload)
}

fn timed_out(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn frame(
    stream: &mut UnixStream,
    current: &impl Fn() -> bool,
) -> io::Result<Option<(u32, Vec<u8>)>> {
    let invalid = io::ErrorKind::InvalidData;
    let mut header = [0; 14];
    match stream.read(&mut header[..1]) {
        Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
        Ok(_) => {}
        Err(err) if timed_out(&err) => return Ok(None),
        Err(err) => return Err(err),
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    read_until(stream, &mut header[1..], deadline, current)?;
    let len = u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize;
    if &header[..6] != MAGIC || len > MAX_PAYLOAD {
        return Err(invalid.into());
    }
    let kind = u32::from_ne_bytes(header[10..14].try_into().unwrap());
    let mut payload = vec![0; len];
    read_until(stream, &mut payload, deadline, current)?;
    Ok(Some((kind, payload)))
}

fn read_until(
    stream: &mut UnixStream,
    mut bytes: &mut [u8],
    deadline: Instant,
    current: &impl Fn() -> bool,
) -> io::Result<()> {
    while !bytes.is_empty() {
        if !current() || Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match stream.read(bytes) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => bytes = &mut bytes[read..],
            Err(err) if timed_out(&err) || err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Change {
    change: String,
}
fn changed(kind: u32, payload: &[u8]) -> io::Result<bool> {
    match kind {
        kind if kind == EVENT | 6 => Err(io::ErrorKind::ConnectionAborted.into()),
        kind if kind == EVENT || kind == EVENT | 1 => Ok(true),
        kind if kind == EVENT | 3 => Ok(serde_json::from_slice::<Change>(payload)
            .map(|evt| {
                matches!(
                    evt.change.as_str(),
                    "new" | "close" | "fullscreen_mode" | "move" | "floating"
                )
            })
            .unwrap_or(true)),
        _ => Ok(false),
    }
}

fn response(
    stream: &mut UnixStream,
    kind: u32,
    current: &impl Fn() -> bool,
    stale: &mut bool,
) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + Duration::from_secs(1);
    while current() && Instant::now() < deadline {
        if let Some((received, data)) = frame(stream, current)? {
            if received == kind {
                return Ok(data);
            }
            if received & EVENT == 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            *stale |= changed(received, &data)?;
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

#[derive(Deserialize)]
struct Subscribed {
    success: bool,
}

fn read_session(
    mut stream: UnixStream,
    current: impl Fn() -> bool,
    mut emit: impl FnMut(Vec<Rule>),
) -> io::Result<()> {
    send(
        &mut stream,
        SUBSCRIBE,
        br#"["window","workspace","output","shutdown"]"#,
    )?;
    let success: Subscribed = parse(&response(&mut stream, SUBSCRIBE, &current, &mut false)?)?;
    if !success.success {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut dirty = true;
    while current() {
        if std::mem::take(&mut dirty) {
            send(&mut stream, WORKSPACES, b"")?;
            let workspaces = response(&mut stream, WORKSPACES, &current, &mut dirty)?;
            send(&mut stream, TREE, b"")?;
            let tree = response(&mut stream, TREE, &current, &mut dirty)?;
            if !dirty && current() {
                emit(snapshot(&workspaces, &tree)?);
            }
        } else if let Some((kind, payload)) = frame(&mut stream, &current)? {
            dirty |= changed(kind, &payload)?;
        }
    }
    Ok(())
}

fn parse<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> io::Result<T> {
    serde_json::from_slice(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
}

#[derive(Deserialize)]
struct Area {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}
#[derive(Deserialize)]
struct Workspace {
    name: String,
    visible: bool,
    output: String,
    rect: Area,
}
#[derive(Deserialize)]
struct Node {
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    fullscreen_mode: Option<u32>,
    window: Option<u32>,
    #[serde(default)]
    nodes: Vec<Node>,
    #[serde(default)]
    floating_nodes: Vec<Node>,
}
impl Node {
    fn children(&self) -> impl Iterator<Item = &Node> {
        self.nodes.iter().chain(&self.floating_nodes)
    }
    fn clients(&self) -> BTreeSet<u32> {
        let mut ids = self.window.into_iter().collect::<BTreeSet<_>>();
        for node in self.children() {
            ids.extend(node.clients());
        }
        ids
    }
    fn rules(&self, workspace: &Workspace, output: &mut Vec<Rule>) {
        if self.kind == "con" || self.kind == "floating_con" {
            if let Some(mode @ (1 | 2)) = self.fullscreen_mode {
                let clients = self.clients();
                if !clients.is_empty() {
                    let Area {
                        x,
                        y,
                        width: w,
                        height: h,
                    } = workspace.rect;
                    output.push(Rule {
                        output: workspace.output.clone(),
                        rect: Rect { x, y, w, h },
                        global: mode == 2,
                        clients,
                    });
                }
            }
        }
        for node in self.children() {
            node.rules(workspace, output);
        }
    }
}

fn snapshot(workspaces: &[u8], tree: &[u8]) -> io::Result<Vec<Rule>> {
    fn walk(node: &Node, spaces: &[Workspace], rules: &mut Vec<Rule>) {
        if node.kind == "workspace" {
            if let Some(workspace) = spaces.iter().find(|space| {
                space.visible
                    && !space.output.starts_with("__")
                    && node.name.as_deref() == Some(&space.name)
            }) {
                for child in node.children() {
                    child.rules(workspace, rules);
                }
            }
        } else {
            for child in node.children() {
                walk(child, spaces, rules);
            }
        }
    }
    let spaces: Vec<Workspace> = parse(workspaces)?;
    let root: Node = parse(tree)?;
    let mut rules = Vec::new();
    walk(&root, &spaces, &mut rules);
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::geometry::Monitor;

    const SPACES: &[u8] = br#"[
        {"name":"live","output":"left","visible":true,"rect":{"x":0,"y":0,"width":100,"height":120}},
        {"name":"hidden","output":"right","visible":false,"rect":{"x":100,"y":0,"width":100,"height":120}}
    ]"#;
    const LOCAL: &[u8] = br#"{"type":"root","nodes":[
        {"type":"output","name":"left","fullscreen_mode":2,"nodes":[
            {"type":"workspace","name":"live","fullscreen_mode":1,"nodes":[
                {"type":"con","fullscreen_mode":1,"nodes":[{"type":"con","window":3},{"type":"con","window":5}]}
            ]},
            {"type":"workspace","name":"hidden","fullscreen_mode":1,"nodes":[{"type":"con","window":7,"fullscreen_mode":2}]}
        ]}
    ]}"#;

    fn outputs() -> Desktop {
        Desktop {
            monitors: ["left", "right"]
                .into_iter()
                .enumerate()
                .map(|(i, name)| Monitor {
                    id: i as u64,
                    names: vec![name.into()],
                    rect: Rect {
                        x: 100 * i as i32,
                        y: 0,
                        w: 100,
                        h: 120,
                    },
                    primary: i == 0,
                    reservations: Vec::new(),
                })
                .collect(),
            ..Desktop::default()
        }
    }

    #[test]
    fn only_visible_application_groups_apply_to_their_output_or_all_outputs() {
        let local = snapshot(SPACES, LOCAL).unwrap();
        assert_eq!(local.len(), 1);
        assert_eq!(affected(&outputs(), &local), BTreeSet::from([0]));
        let mut global = local;
        global[0].global = true;
        assert_eq!(affected(&outputs(), &global), BTreeSet::from([0, 1]));
        let mut own = outputs();
        own.own_windows.extend([3, 5]);
        assert!(affected(&own, &global).is_empty());
    }

    fn send_event(stream: &mut UnixStream, kind: u32, body: &[u8]) {
        let mut packet = MAGIC.to_vec();
        packet.extend((body.len() as u32).to_ne_bytes());
        packet.extend(kind.to_ne_bytes());
        packet.extend(body);
        stream.write_all(&packet).unwrap();
    }

    #[test]
    fn subscribe_precedes_snapshots_and_an_interleaved_event_invalidates_the_pair() {
        let (reader, mut peer) = UnixStream::pair().unwrap();
        reader.set_read_timeout(Some(IO_WAIT)).unwrap();
        peer.set_read_timeout(Some(IO_WAIT)).unwrap();
        let writer = thread::spawn(move || {
            let recv = |peer: &mut UnixStream, expected| {
                let (kind, _) = frame(peer, &|| true).unwrap().unwrap();
                assert_eq!(kind, expected);
            };
            recv(&mut peer, SUBSCRIBE);
            send_event(&mut peer, SUBSCRIBE, br#"{"success":true}"#);
            recv(&mut peer, WORKSPACES);
            send_event(&mut peer, WORKSPACES, SPACES);
            recv(&mut peer, TREE);
            send_event(&mut peer, EVENT | 3, br#"{"change":"fullscreen_mode"}"#);
            // Old or malformed data is immaterial once the pair is stale.
            send_event(&mut peer, TREE, b"obsolete");
            recv(&mut peer, WORKSPACES);
            send_event(&mut peer, WORKSPACES, SPACES);
            recv(&mut peer, TREE);
            send_event(&mut peer, TREE, LOCAL);
        });
        let mut results = Vec::new();
        assert!(read_session(reader, || true, |rules| results.push(rules)).is_err());
        assert_eq!(results.len(), 1);
        assert_eq!(affected(&outputs(), &results[0]), BTreeSet::from([0]));
        writer.join().unwrap();
    }
}
