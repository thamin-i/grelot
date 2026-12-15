//! M06. Exercise real playback scoping through disposable null sinks.
use grelot::{
    diagnostics::Writer,
    media::{
        audio::{Audio, Scope},
        wire::Pcm,
    },
};
use grelot_core::{Id, Revision};
use std::{
    io,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn until(label: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(Instant::now() < end, "playback probe timed out at {label}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn main() {
    assert_eq!(std::env::var("GRELOT_M01_ISOLATED").as_deref(), Ok("1"));
    let writer = Writer::start(io::stderr(), false);
    let audio = Audio::new(0.75, writer.sink.clone()).unwrap();
    until("connection", || audio.session().is_some());
    let play = |id, output, serial| {
        let bytes = (0..240_000)
            .flat_map(|i| (if i % 80 < 40 { 5000_i16 } else { -5000_i16 }).to_le_bytes())
            .collect();
        audio.play(
            Revision {
                id: Id::new(id).unwrap(),
                serial,
            },
            output,
            Pcm {
                rate: 48_000,
                channels: 1,
                bytes,
            },
            audio.session()?,
        )
    };
    let a = play(1, 1, 1).unwrap();
    let b = play(2, 2, 2).unwrap();
    let c = play(3, 2, 3).unwrap();
    let d = play(4, 2, 4).unwrap();
    assert!(play(5, 2, 5).is_none());
    until("four starts", || {
        [&a, &b, &c, &d].iter().all(|t| t.confirmed_at().is_some())
    });
    let (tx, rx) = mpsc::channel();
    assert!(audio.stop(Scope::Output(1), move || {
        tx.send(()).unwrap();
    }));
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(a.finished());
    assert!(!b.finished() && !c.finished() && !d.finished());

    until("ready after scoped stop", || audio.session().is_some());
    let newest = play(2, 2, 6)
        .unwrap_or_else(|| panic!("replacement admission gated, session={:?}", audio.session()));
    until("replacement start", || newest.confirmed_at().is_some());
    assert!(b.finished());
    assert!(!c.finished() && !d.finished());
    let (tx, rx) = mpsc::channel();
    assert!(audio.stop(Scope::All, move || {
        tx.send(()).unwrap();
    }));
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(newest.finished() && c.finished() && d.finished());
    drop(audio);
    assert!(writer.shutdown());
    println!(
        "M06 playback peak streams=4 pcm_bytes=1920000; scoped stop, same-ID teardown and stop-all confirmed"
    );
}
