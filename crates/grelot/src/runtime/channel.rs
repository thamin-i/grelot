use glib::{ControlFlow, IOCondition, MainContext, Priority, Source, thread_guard::ThreadGuard};
use grelot_core::DISPATCH_LIMIT;
use std::{
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
};

const CAPACITY: usize = 256;
const ORDINARY: usize = CAPACITY - 32;

struct Shared<T> {
    tx: SyncSender<T>,
    wake: UnixStream,
    occupied: AtomicUsize,
}

/// Reserving uses the same budget as enqueued items. Sending reserved work
/// cannot be displaced by an intervening input or another completion.
pub struct Port<T>(Arc<Shared<T>>);
impl<T> Clone for Port<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
pub struct Permit<T> {
    port: Port<T>,
    sent: bool,
}
impl<T> Drop for Permit<T> {
    fn drop(&mut self) {
        if !self.sent {
            self.port.0.occupied.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn wake(socket: &UnixStream) {
    // When the socket is full, an unread wake already exists.
    let mut socket = socket;
    loop {
        match socket.write(&[1]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            _ => break,
        }
    }
}

impl<T> Permit<T> {
    pub fn send(mut self, event: T) -> bool {
        if self.port.0.tx.try_send(event).is_err() {
            return false;
        }
        self.sent = true;
        wake(&self.port.0.wake);
        true
    }
}
impl<T> Port<T> {
    #[cfg(test)]
    pub fn occupied(&self) -> usize {
        self.0.occupied.load(Ordering::Acquire)
    }

    pub fn reserve(&self, control: bool) -> Option<Permit<T>> {
        let limit = if control { CAPACITY } else { ORDINARY };
        self.0
            .occupied
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < limit).then_some(n + 1)
            })
            .ok()?;
        Some(Permit {
            port: self.clone(),
            sent: false,
        })
    }
}

pub struct Inbox<T> {
    rx: Receiver<T>,
    signal: UnixStream,
    port: Port<T>,
}

pub fn pair<T>() -> io::Result<(Port<T>, Inbox<T>)> {
    let (wake, signal) = UnixStream::pair()?;
    wake.set_nonblocking(true)?;
    signal.set_nonblocking(true)?;
    let (tx, rx) = mpsc::sync_channel(CAPACITY);
    let port = Port(Arc::new(Shared {
        tx,
        wake,
        occupied: AtomicUsize::new(0),
    }));
    Ok((port.clone(), Inbox { rx, signal, port }))
}

impl<T: 'static> Inbox<T> {
    fn dispatch(&mut self, mut handle: impl FnMut(T)) {
        let mut signal = &self.signal;
        let _ = signal.read(&mut [0; CAPACITY]);
        for _ in 0..DISPATCH_LIMIT {
            let Ok(event) = self.rx.try_recv() else {
                return;
            };
            self.port.0.occupied.fetch_sub(1, Ordering::AcqRel);
            handle(event);
        }
        // There may be unread events even when the wake bytes were drained.
        wake(&self.port.0.wake);
    }

    pub fn attach(self, context: &MainContext, handle: impl FnMut(T) + 'static) -> Source {
        let fd = self.signal.as_raw_fd();
        let mut data = ThreadGuard::new((self, handle));
        let source = glib::source::unix_fd_source_new(
            fd,
            IOCondition::IN,
            Some("grelot-inbox"),
            Priority::DEFAULT,
            move |_, _| {
                let (inbox, handle) = data.get_mut();
                inbox.dispatch(handle);
                ControlFlow::Continue
            },
        );
        source.attach(Some(context));
        source
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_fifo_keeps_completion_space_and_dispatches_in_batches() {
        let (p, mut inbox) = pair().unwrap();
        for n in 0..224 {
            assert!(p.reserve(false).unwrap().send(n));
        }
        assert!(p.reserve(false).is_none());
        let completion = p.reserve(true).unwrap();
        for n in 224..255 {
            assert!(p.reserve(true).unwrap().send(n));
        }
        assert!(p.reserve(true).is_none());
        assert!(completion.send(255));
        for start in [0, 64, 128, 192] {
            let mut observed = Vec::new();
            inbox.dispatch(|event| observed.push(event));
            assert_eq!(observed, (start..start + 64).collect::<Vec<_>>());
        }
        assert!(p.reserve(false).is_some());
        println!("CHANNEL entries=256 reserved=32 dispatch_limit=64 delivered=256");
    }
}
