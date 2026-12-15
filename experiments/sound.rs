//! F07. Dispatch libpulse events, then cancel a playing synthetic stream.
use libpulse_binding::{
    context::{Context, FlagSet as ContextFlags, State as ContextState},
    mainloop::standard::{IterateResult, Mainloop},
    sample::{Format, Spec},
    stream::{FlagSet, SeekMode, State, Stream},
};
use std::{cell::Cell, rc::Rc};
fn dispatch(ml: &mut Mainloop) {
    assert!(matches!(ml.iterate(true), IterateResult::Success(_)));
}
fn main() {
    let mut ml = Mainloop::new().unwrap();
    let mut ctx = Context::new(&ml, "M01").unwrap();
    ctx.connect(None, ContextFlags::NOAUTOSPAWN, None).unwrap();
    while ctx.get_state() != ContextState::Ready {
        assert!(!matches!(
            ctx.get_state(),
            ContextState::Failed | ContextState::Terminated
        ));
        dispatch(&mut ml);
    }
    let spec = Spec {
        format: Format::S16le,
        channels: 1,
        rate: 48000,
    };
    let mut stream = Stream::new(&mut ctx, "fixture", &spec, None).unwrap();
    let started = Rc::new(Cell::new(false));
    let flag = started.clone();
    stream.set_started_callback(Some(Box::new(move || flag.set(true))));
    stream
        .connect_playback(None, None, FlagSet::NOFLAGS, None, None)
        .unwrap();
    while stream.get_state() != State::Ready {
        assert!(!matches!(
            stream.get_state(),
            State::Terminated | State::Failed
        ));
        dispatch(&mut ml);
    }
    let tone: Vec<u8> = (0..96000)
        .flat_map(|i| if i % 96 < 48 { 2000_i16 } else { -2000_i16 }.to_le_bytes())
        .collect();
    stream.write_copy(&tone, 0, SeekMode::Relative).unwrap();
    let _start = stream.trigger(None);
    while !started.get() {
        dispatch(&mut ml);
    }
    let cork = Rc::new(Cell::new(None));
    let flush = Rc::new(Cell::new(None));
    let flag = cork.clone();
    let _c = stream.cork(Some(Box::new(move |ok| flag.set(Some(ok)))));
    let flag = flush.clone();
    let _f = stream.flush(Some(Box::new(move |ok| flag.set(Some(ok)))));
    while cork.get().is_none() || flush.get().is_none() {
        dispatch(&mut ml);
    }
    assert_eq!((cork.get(), flush.get()), (Some(true), Some(true)));
    assert!(stream.is_corked().unwrap());
    stream.disconnect().unwrap();
    ctx.disconnect();
    println!("started, cork and flush confirmed");
}
