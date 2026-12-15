use grelot::diagnostics::{Event, Fault, Writer};
use std::{
    io::{self, Write},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

// Deterministically hold the first write, then allow the sink to recover.
struct Gate {
    reached: mpsc::Sender<()>,
    resume: Option<mpsc::Receiver<()>>,
    buffer: Arc<Mutex<Vec<u8>>>,
    broken: bool,
}
impl Write for Gate {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(wait) = self.resume.take() {
            self.reached.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
            if self.broken {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
        }
        self.buffer.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn bounded_flood_and_recovery() {
    for broken in [false, true] {
        let (reached, started) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Writer::start(
            Gate {
                reached,
                resume: Some(resume),
                buffer: buffer.clone(),
                broken,
            },
            false,
        );
        writer.sink.report(Event::Dispatch(1));
        writer.sink.report(Event::Failure(Fault::Audio));
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        for _ in 0..10_000 {
            writer.sink.report(Event::Failure(Fault::Audio))
        }
        release.send(()).unwrap();
        assert!(writer.shutdown());
        let output = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        assert_eq!(output.lines().count(), if broken { 2 } else { 3 });
        assert!(!output.contains("DEBUG"));
        assert!(output.contains("repeats=224"));
        assert!(output.contains(if broken {
            "dropped count=9777"
        } else {
            "dropped count=9776"
        }));
        println!("DIAGNOSTICS broken={broken} {output:?}");
    }
}
#[test]
fn independent_codes_and_required_reports() {
    let (out, mut input) = std::os::unix::net::UnixStream::pair().unwrap();
    let writer = Writer::start(out, false);
    for _ in 0..2 {
        writer.sink.report(Event::Failure(Fault::Audio));
        writer.sink.report(Event::Failure(Fault::Storage));
    }
    writer.sink.report(Event::Recovered(Fault::Storage));
    writer.sink.report(Event::RestartPending);
    writer.sink.report(Event::Retention(42));
    assert!(writer.shutdown());
    let mut result = String::new();
    std::io::Read::read_to_string(&mut input, &mut result).unwrap();
    assert_eq!(result.matches("repeats=1").count(), 2);
    assert!(result.contains("restart_pending") && result.contains("retention_removed count=42"));
}
